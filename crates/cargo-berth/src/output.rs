//! The frozen JSON output contract for `cargo-berth`.
//!
//! Every JSON response retains the original six-field envelope and adds one
//! typed `payload` field. Consumers can continue reading the original fields,
//! while newer consumers use `payload` instead of scraping `message`.

use std::collections::BTreeSet;
use std::collections::HashSet;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fmt::Write as _;
use std::mem::take;
use std::path::Path;
use std::sync::OnceLock;

use schemars::JsonSchema;
use schemars::Schema;
use serde::Deserialize;
use serde::Serialize;
use serde::ser::SerializeStruct as _;
#[cfg(test)]
use serde_json::Error;
use serde_json::Map;
use serde_json::Value;

use crate::alert;
use crate::alert::Alert;
use crate::alert::AlertRouting;
use crate::alert::CoverCause;
use crate::alert::UncoveredComparison;
use crate::answer;
use crate::answer::ContradictedOrdering;
use crate::answer::OverlapApprover;
use crate::answer::RecordedOrderings;
use crate::answer::SuggestedOrdering;
use crate::board;
use crate::board::BoardModel;
use crate::board::BoardReportRendering;
use crate::board::RecordedOverlapAnswer;
use crate::board::ReservationOrderingEdge;
use crate::config::DefaultAnswer;
use crate::config::InitializationState;
use crate::constants::EARLIER_CLAIMS_NOT_READ_DETAIL;
use crate::constants::EARLIER_CLAIMS_NOT_READ_SUMMARY;
use crate::constants::HOLDER_UNREAD_SUMMARY;
use crate::constants::IMMEDIATE_STOP_SUMMARY;
use crate::constants::KEEP_HEAD_STEP;
use crate::constants::KEPT_WORK_SUMMARY;
use crate::constants::LIST_RESERVATIONS;
use crate::constants::MAXIMUM_EARLIER_INCIDENTS;
use crate::constants::REVIEW_JOURNAL;
use crate::constants::REVIEW_ORDER;
use crate::constants::SAVED_WORK_SYSTEM_MESSAGE;
use crate::coordination_identity;
use crate::coordination_identity::CoordinationIdentityRejection;
use crate::drift::DriftEffect;
use crate::drift::DriftNotCheckedReason;
use crate::drift::DriftOutcome;
use crate::drift::DriftPathAttributionOutcome;
use crate::drift::DriftReport;
use crate::drift::DriftScopeAcquisition;
use crate::drift::IncursionCommit;
use crate::drift::IncursionCommitOrigin;
use crate::drift::PostWriteFreePathProtection;
use crate::drift::ReservationDriftResult;
use crate::edge::EdgeDeclarationRejection;
use crate::edge::EdgeHold;
use crate::edge::EdgeOrderingTarget;
use crate::edge::EdgeReadiness;
use crate::edge::IntegrationHold;
use crate::edge::OrderingCycle;
use crate::edge::OrderingEdge;
use crate::edge::UnintegratedPredecessorEvidence;
use crate::exit::BerthExit;
use crate::feedback_effect::FactEffect;
use crate::feedback_effect::FeedbackEffect;
use crate::feedback_effect::StopCause;
use crate::gate::EnteringWork;
use crate::gate::GateError;
use crate::gate::IntegrationViolation;
use crate::gate::install::ActiveManagedHookInstallation;
use crate::gate::install::ManagedHookActivationOutcome;
use crate::gate::install::ManagedHookInstallation;
use crate::gate::permit::ForcedIntegrationPermitReplayError;
use crate::git::CheckpointOwnershipCheck;
use crate::git::DeferredMaintenance;
use crate::git::GitError;
use crate::git::RetentionMaintenance;
use crate::git::UnlandedAcceptedFiles;
use crate::git::UnprovenPhasePart;
use crate::ids::CoordinationRunId;
use crate::ids::EventId;
use crate::ids::ForcedIntegrationPermitId;
use crate::ids::GitObjectId;
use crate::ids::ProjectionGeneration;
use crate::ids::RecordedAt;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ids::WireOrderedReservationIds;
use crate::ids::WorktreeId;
use crate::ledger::CanonicalWorktreeRoot;
use crate::ledger::ClaimSource;
use crate::ledger::ClaimTarget;
use crate::ledger::CollisionPathSet;
use crate::ledger::ForeignReservationIdSet;
use crate::ledger::FullRefName;
use crate::ledger::IncursionIncidentId;
use crate::ledger::IntegrationTarget;
use crate::ledger::JournalCompaction;
use crate::ledger::JournalCompactionError;
use crate::ledger::JournalOperation;
use crate::ledger::JournalRecords;
use crate::ledger::LedgerError;
use crate::ledger::LedgerInitialization;
use crate::ledger::LedgerTransactionError;
use crate::ledger::MUTATING_VERB_CONTENTION_TOLERANCE;
use crate::ledger::OrderingClaimOrigin;
use crate::ledger::OrderingCycleRepair;
use crate::ledger::ReservationPurpose;
use crate::ledger::ReservationScope;
use crate::ledger::ReservationScopeSet;
use crate::ledger::ScopeKind;
use crate::ledger::SkippedIntegrationHoldSet;
use crate::ledger::TargetFallback;
use crate::ledger::TargetSource;
use crate::ledger::TrunkObservationAtClaim;
use crate::presentation;
use crate::presentation::EmptyRenderedBlocks;
use crate::presentation::EnvelopePresentation;
use crate::presentation::NonEmptyRenderedBlocks;
use crate::presentation::RenderedOutputBlock;
use crate::reconcile::ReconciledSettlement;
use crate::reconcile::ReconciliationReport;
use crate::reconcile::StaleProtection;
use crate::reconcile::StaleUnlandedReservation;
use crate::reservation::EffectiveMergeExtent;
use crate::reservation::IncursionIncidentStatus;
use crate::reservation::IntegrationEvidenceStatus;
use crate::reservation::IntegrationProofState;
use crate::reservation::IntegrationTrunkSnapshot;
use crate::reservation::LifecycleTransitionError;
use crate::reservation::MergeExtent;
use crate::reservation::ProtectedReservationTip;
use crate::reservation::RaceExtent;
use crate::reservation::RecordedTarget;
use crate::reservation::ReleaseDisposition;
use crate::reservation::ReleaseRevalidationSubject;
use crate::reservation::Reservation;
use crate::reservation::ReservationConflict;
use crate::reservation::ReservationLifecycleSnapshot;
use crate::reservation::ReservationReplayError;
use crate::reservation::RetainedReservationSet;
use crate::reservation::phase_boundary::UnreservedCheckpointFile;
use crate::session::CurrentSessionMappingRemoval;
use crate::session::EarlierClaimsNotRead;
use crate::session::SessionIdentityMappingPublication;
use crate::target_upstreams::TargetUpstreams;
use crate::target_upstreams::UnreadTargetReason;
use crate::target_upstreams::UnreadTargetUpstream;
use crate::told_incursion::ToldIncursion;
use crate::told_incursion::ToldIncursions;
use crate::unread_holder::UnreadHolderRefusal;
use crate::verb::claim::ClaimAnswerPolicy;
use crate::verb::claim::PhaseReservationCandidate;
use crate::verb::claim::ReservationAcquisition;
use crate::verb::claim::ReservationAcquisitionKind;
use crate::worktree::WorktreeEnrollmentReport;

const INITIALIZED_MESSAGE: &str = "Initialized the cargo-berth ledger.";
const PROJECTION_REPAIRED_MESSAGE: &str =
    "Rebuilt reservations.json from journal truth without changing the journal.";
const JOURNAL_NOTHING_TO_COMPACT_MESSAGE: &str = "The journal holds no superseded observation or expired, unreferenced history; it is unchanged.";
const BOARD_READY_MESSAGE: &str =
    "The reservation board was read. Use `cargo-berth board --json` to inspect it.";
const AMBIGUOUS_RESERVATION_RECOVERY_COMMAND: &str =
    "cargo-berth check --reservation <reservation-id> --path <path>";

/// The one sentence a fail-open edit decision states, wherever it is rendered.
const LEDGER_UNREADABLE_FAIL_OPEN_MESSAGE: &str = "cargo-berth could not establish edit safety; editing is allowed because ledger loss fails open.";
const CHECK_REJECTED_REQUEST_SUMMARY: &str =
    "cargo-berth rejected this edit because it could not accept the request.";
const CHECK_CONTENTION_SUMMARY: &str = "cargo-berth rejected this edit because another cargo-berth operation still holds the ledger lock.";
/// The clause a hook-facing response states when the ledger could not be read at all.
const LEDGER_UNREADABLE_CONDITION: &str = "cargo-berth could not read the reservation ledger";
/// The clause a hook-facing response states when the bounded lock wait ran out.
const LEDGER_LOCK_DEADLINE_CONDITION: &str = "cargo-berth exhausted its ledger-lock deadline";
/// The summary a drift response states when it could not settle which reservation to compare.
const DRIFT_SELECTION_SUMMARY: &str =
    "cargo-berth could not select or validate the drift reservation.";
/// The command an unreadable board ledger tells the reader to run once it is repaired.
const BOARD_LEDGER_RECOVERY: &str =
    "Run `cargo-berth board --json` again after repairing the ledger.";
/// The command an exhausted board lock deadline tells the reader to run once it is free.
const BOARD_CONTENTION_RECOVERY: &str = "Run `cargo-berth board --json` when the ledger is free.";
/// The summary a post-Bash response falls back to when no verb stated its condition.
const UNSTATED_CONDITION_SUMMARY: &str = "cargo-berth could not inspect this Bash call.";
/// The summary a response states when this run was refused the scopes it would have taken.
///
/// It says acquisition and nothing else on purpose: the observation, the classification and
/// the report all ran, and only the taking was withheld.
const SCOPE_ACQUISITION_REFUSED_SUMMARY: &str =
    "cargo-berth refused this run's scope acquisition in a worktree another run occupies.";
#[cfg(test)]
const UNIMPLEMENTED_MESSAGE: &str = "The reservation engine is not implemented.";

/// The generated-output contract version reported by every response envelope.
pub(crate) const OUTPUT_CONTRACT_VERSION: u32 = 7;

/// The JSON Schema extension that records a failed closed-value selector transform.
pub(crate) const CLOSED_VALUE_SELECTOR_TRANSFORM_FAILURE_KEY: &str =
    "x-cargo-berth-closed-value-selector-transform-failure";

enum PropertySelectorValues<'schema> {
    Open,
    Closed(Vec<&'schema Value>),
}

impl<'schema> From<&'schema Value> for PropertySelectorValues<'schema> {
    fn from(property_schema: &'schema Value) -> Self {
        property_schema
            .get("enum")
            .and_then(Value::as_array)
            .map(|values| values.iter().collect())
            .or_else(|| {
                property_schema
                    .get("oneOf")
                    .and_then(Value::as_array)
                    .and_then(|alternatives| {
                        alternatives
                            .iter()
                            .map(|alternative| alternative.get("const"))
                            .collect()
                    })
            })
            .map_or(Self::Open, Self::Closed)
    }
}

enum ClosedValueSelectorTransformFailure {
    ObjectSchemaUnavailable,
    ObjectTypeRequired,
    ObjectPropertiesUnavailable,
    RequiredPropertiesUnavailable,
    PropertyCardinality { actual: usize },
    SelectorNotRequired { member: String },
    NoKnownValues { member: String },
    NonStringValue { member: String },
    DuplicateKnownValue { member: String, value: String },
}

impl ClosedValueSelectorTransformFailure {
    const fn kind(&self) -> &'static str {
        match self {
            Self::ObjectSchemaUnavailable => "object_schema_unavailable",
            Self::ObjectTypeRequired => "object_type_required",
            Self::ObjectPropertiesUnavailable => "object_properties_unavailable",
            Self::RequiredPropertiesUnavailable => "required_properties_unavailable",
            Self::PropertyCardinality { .. } => "property_cardinality",
            Self::SelectorNotRequired { .. } => "selector_not_required",
            Self::NoKnownValues { .. } => "no_known_values",
            Self::NonStringValue { .. } => "non_string_value",
            Self::DuplicateKnownValue { .. } => "duplicate_known_value",
        }
    }
}

impl From<ClosedValueSelectorTransformFailure> for Schema {
    fn from(failure: ClosedValueSelectorTransformFailure) -> Self {
        let mut details = Map::new();
        details.insert("kind".to_owned(), Value::String(failure.kind().to_owned()));
        match failure {
            ClosedValueSelectorTransformFailure::ObjectSchemaUnavailable
            | ClosedValueSelectorTransformFailure::ObjectTypeRequired
            | ClosedValueSelectorTransformFailure::ObjectPropertiesUnavailable
            | ClosedValueSelectorTransformFailure::RequiredPropertiesUnavailable => {},
            ClosedValueSelectorTransformFailure::PropertyCardinality { actual } => {
                details.insert("actual".to_owned(), Value::from(actual));
            },
            ClosedValueSelectorTransformFailure::SelectorNotRequired { member }
            | ClosedValueSelectorTransformFailure::NoKnownValues { member }
            | ClosedValueSelectorTransformFailure::NonStringValue { member } => {
                details.insert("member".to_owned(), Value::String(member));
            },
            ClosedValueSelectorTransformFailure::DuplicateKnownValue { member, value } => {
                details.insert("member".to_owned(), Value::String(member));
                details.insert("value".to_owned(), Value::String(value));
            },
        }

        let mut failed_schema = Map::new();
        failed_schema.insert("not".to_owned(), Value::Object(Map::new()));
        failed_schema.insert(
            CLOSED_VALUE_SELECTOR_TRANSFORM_FAILURE_KEY.to_owned(),
            Value::Object(details),
        );
        failed_schema.into()
    }
}

/// Express that one inline closed scalar selects its containing object's schema.
///
/// The alternatives come from the scalar schema values, so a producer variant added to the
/// selector enum becomes a schema branch without a separate output-contract inventory edit.
pub(crate) fn closed_value_serializes_as_object(schema: &mut Schema) {
    *schema = match closed_value_selector_object_schema(schema) {
        Ok(transformed_schema) => transformed_schema,
        Err(failure) => failure.into(),
    };
}

fn closed_value_selector_object_schema(
    schema: &Schema,
) -> Result<Schema, ClosedValueSelectorTransformFailure> {
    let schema_object = schema
        .as_object()
        .ok_or(ClosedValueSelectorTransformFailure::ObjectSchemaUnavailable)?;
    match schema_object.get("type") {
        Some(Value::String(schema_type)) if schema_type == "object" => {},
        _ => return Err(ClosedValueSelectorTransformFailure::ObjectTypeRequired),
    }
    let properties = schema_object
        .get("properties")
        .and_then(Value::as_object)
        .ok_or(ClosedValueSelectorTransformFailure::ObjectPropertiesUnavailable)?;
    let required_properties = schema_object
        .get("required")
        .and_then(Value::as_array)
        .ok_or(ClosedValueSelectorTransformFailure::RequiredPropertiesUnavailable)?;
    let selectors = properties
        .iter()
        .filter_map(|(member, property_schema)| {
            match PropertySelectorValues::from(property_schema) {
                PropertySelectorValues::Open => None,
                PropertySelectorValues::Closed(values) => Some((member, values)),
            }
        })
        .collect::<Vec<_>>();
    let [(selector, known_values)] = selectors.as_slice() else {
        return Err(ClosedValueSelectorTransformFailure::PropertyCardinality {
            actual: selectors.len(),
        });
    };
    if !required_properties
        .iter()
        .any(|required| required.as_str() == Some(selector.as_str()))
    {
        return Err(ClosedValueSelectorTransformFailure::SelectorNotRequired {
            member: (*selector).clone(),
        });
    }
    if known_values.is_empty() {
        return Err(ClosedValueSelectorTransformFailure::NoKnownValues {
            member: (*selector).clone(),
        });
    }
    let known_values = known_values
        .iter()
        .map(|known_value| {
            known_value.as_str().ok_or_else(|| {
                ClosedValueSelectorTransformFailure::NonStringValue {
                    member: (*selector).clone(),
                }
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut unique_values = BTreeSet::new();
    for known_value in &known_values {
        if !unique_values.insert(*known_value) {
            return Err(ClosedValueSelectorTransformFailure::DuplicateKnownValue {
                member: (*selector).clone(),
                value:  (*known_value).to_owned(),
            });
        }
    }
    let alternatives = known_values
        .into_iter()
        .map(|known_value| {
            let mut alternative_properties = properties.clone();
            alternative_properties.insert(
                (*selector).clone(),
                serde_json::json!({
                    "type": "string",
                    "const": known_value,
                }),
            );
            let mut alternative = schema_object.clone();
            alternative.insert(
                "properties".to_owned(),
                Value::Object(alternative_properties),
            );
            Value::Object(alternative)
        })
        .collect();
    let mut transformed_schema = Map::new();
    transformed_schema.insert("oneOf".to_owned(), Value::Array(alternatives));
    Ok(transformed_schema.into())
}

/// One response from a `cargo-berth` verb.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq)]
#[schemars(rename = "output_envelope")]
pub(crate) struct OutputEnvelope {
    /// Detail of one release pass that `after_checkpoint` uses for the final message.
    #[serde(skip)]
    checkpoint_detail:         CheckpointDetail,
    /// Deferred read maintenance retained for installed-hook rendering.
    #[serde(skip)]
    maintenance_notice:        MaintenanceNotice,
    /// Releases committed by this invocation, rendered once rather than as durable alerts.
    #[serde(skip)]
    automatic_release_notices: Vec<String>,
    /// The generated output contract generation that produced this response.
    output_contract_version:   u32,
    /// The verb that produced this response.
    verb:                      CommandVerb,
    /// The response's lifecycle status.
    status:                    OutputStatus,
    /// The process exit status for this response.
    #[schemars(with = "u8")]
    pub(crate) exit_code:      BerthExit,
    /// Reservations relevant to this response.
    #[schemars(with = "Vec<String>")]
    reservations:              Vec<ReservationId>,
    /// Reservations that block this response.
    #[schemars(with = "Vec<String>")]
    blocked_by:                Vec<ReservationId>,
    /// A human-readable explanation of this response.
    message:                   String,
    /// Render-ready output supplied by the engine that decided this response.
    presentation:              EnvelopePresentation,
    /// The verb-keyed facts consumers need without parsing prose.
    payload:                   OutputPayload,
}

// `OutputEnvelope::serialize` preserves the wire contract and derives maintenance prose through
// `published_message` and `published_presentation` only at publication.
impl Serialize for OutputEnvelope {
    fn serialize<Serializer>(
        &self,
        serializer: Serializer,
    ) -> Result<Serializer::Ok, Serializer::Error>
    where
        Serializer: serde::Serializer,
    {
        let mut output = serializer.serialize_struct("output_envelope", 9)?;
        output.serialize_field("output_contract_version", &self.output_contract_version)?;
        output.serialize_field("verb", &self.verb)?;
        output.serialize_field("status", &self.status)?;
        output.serialize_field("exit_code", &self.exit_code)?;
        output.serialize_field("reservations", &self.reservations)?;
        output.serialize_field("blocked_by", &self.blocked_by)?;
        output.serialize_field("message", &self.published_message())?;
        output.serialize_field("presentation", &self.published_presentation())?;
        output.serialize_field("payload", &self.payload)?;
        output.end()
    }
}

/// Read maintenance feedback retained independently of rendered prose.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
enum MaintenanceNotice {
    #[default]
    None,
    Deferred(Box<DeferredMaintenance>),
}

/// How one drift check ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DriftCheckEnd {
    /// The check compared each reservation that it had to compare, and no other run refused its
    /// claim.
    Completed,
    /// `session_worktree_mismatch` refused the check. The same state gives the same refusal.
    WorktreeMismatch,
    /// The check ended, but another run holds the scope, and the next call must ask for it again.
    ClaimRefused,
    /// The check covered nothing for another reason, also when a hook shows no text.
    NotCompleted,
}

/// Trusted rendering produced inside the installed `PostToolUse` engine process.
pub(crate) enum PostToolUseRendering {
    /// The hook has no feedback to publish.
    NoFeedback,
    /// The hook can publish this complete typed feedback without another validator process.
    Feedback {
        summary: String,
        detail:  String,
        effect:  FeedbackEffect,
    },
}

/// The live state of the reported incursions decides what the response carries, and it is not
/// known.
///
/// A drift answer alone cannot say whether an incursion it observed still needs an
/// answer, because the incident may already have been resolved. The engine reconciles
/// again and renders against that live state before it states anything.
#[derive(Debug)]
pub(crate) struct UndecidedIncursions;

/// Which incursions of a drift response its rendering states.
enum IncursionStatements<'answer> {
    /// The incidents of these reservations decide which incursions are still outstanding.
    DecidedBy {
        reservations:    &'answer RetainedReservationSet,
        /// The reported incidents that are still outstanding.
        outstanding:     HashSet<IncursionIncidentId>,
        /// The incursions that the reader of the answer was told, and each reported incursion of
        /// `outstanding`. The rendering adds only the earlier incidents that it states.
        told_incursions: &'answer mut ToldIncursions,
    },
    /// The hook could not read the current incidents, so the hook of the next Bash call states
    /// them.
    LeftToNextCall,
}

/// The lines of one `PostToolUse` feedback, and each [`StopCause`] of its stop lines.
///
/// [`Self::state`] adds a line to `stop_lines` only together with its [`StopCause`]. Feedback with
/// a stop line then cannot become a [`FeedbackEffect::Notice`].
#[derive(Debug, Default)]
struct FeedbackLines {
    stop_causes:  BTreeSet<StopCause>,
    stop_lines:   Vec<String>,
    notice_lines: Vec<String>,
}

impl FeedbackLines {
    /// Add the line of one fact, with the cause of the fact when the fact stops the run.
    fn state(&mut self, fact_effect: FactEffect, line: String) {
        match fact_effect {
            FactEffect::Stop(stop_cause) => {
                self.stop_causes.insert(stop_cause);
                self.stop_lines.push(line);
            },
            FactEffect::Notice => self.notice_lines.push(line),
        }
    }

    /// Return every cause, and every line with the lines of a stop first.
    fn into_causes_and_lines(self) -> (BTreeSet<StopCause>, Vec<String>) {
        let mut lines = self.stop_lines;
        lines.extend(self.notice_lines);
        (self.stop_causes, lines)
    }
}

/// A verb named in a JSON response.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "command_verb")]
#[serde(rename_all = "snake_case")]
pub(crate) enum CommandVerb {
    /// Initialize the shared ledger.
    Init,
    /// Show the reservation board.
    Board,
    /// Check a proposed path footprint.
    Check,
    /// Claim paths for a reservation.
    Claim,
    /// Compare observed changes with one or more active reservations.
    Drift,
    /// Release a reservation at a checkpoint.
    Release,
    /// Record an ordering relationship.
    Sequence,
    /// Integrate a reservation into its integration target.
    Integrate,
    /// Resolve a stuck reservation after inspecting its condition.
    Resolve,
    /// Renew a reservation's explicit activity record.
    Renew,
    /// Replace a live reservation's integration target.
    Retarget,
    /// Manage the current process's disposable coordination identity.
    Identity,
}

impl CommandVerb {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Init => "init",
            Self::Board => "board",
            Self::Check => "check",
            Self::Claim => "claim",
            Self::Drift => "drift",
            Self::Release => "release",
            Self::Sequence => "sequence",
            Self::Integrate => "integrate",
            Self::Resolve => "resolve",
            Self::Renew => "renew",
            Self::Retarget => "retarget",
            Self::Identity => "identity",
        }
    }
}

/// Whether the post-commit hook should stay silent or print a warning.
pub(crate) enum PostCommitRendering {
    /// The full comparison found nothing the hook needs to report.
    Silent,
    /// The hook must print this diagnostic while leaving the commit standing.
    Warning(String),
}

/// The subject whose journal replay failed.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "replay_failure_subject")]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
enum ReplayFailureSubject {
    /// A retained reservation or reservation mutation was invalid.
    Reservation(#[schemars(with = "String")] ReservationId),
    /// A retained incursion-incident record was invalid.
    IncursionIncident(#[schemars(with = "String")] IncursionIncidentId),
    /// A retained forced-integration permit record was invalid.
    ForcedIntegrationPermit(#[schemars(with = "String")] ForcedIntegrationPermitId),
}

/// The command-level effect of a replay failure.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "replay_failure_effect")]
#[serde(rename_all = "snake_case")]
enum ReplayFailureEffect {
    /// No command can safely continue from the rejected journal sequence.
    HardStop,
}

/// A typed ledger replay failure that does not require parsing `message`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "replay_failure")]
pub(crate) struct ReplayFailurePayload {
    /// The hook uses the journal path before serialization.
    #[serde(skip)]
    journal: String,
    /// The exact replay invariant that rejected the journal.
    reason:  ReplayFailureReason,
    /// The reservation or incursion incident identified by that invariant.
    subject: ReplayFailureSubject,
    /// The command-level consequence shared by every replay failure.
    effect:  ReplayFailureEffect,
}

impl ReplayFailurePayload {
    fn rendered_reason(&self) -> String {
        serde_json::to_string(&self.reason).map_or_else(
            |_| "unknown_replay_failure".to_owned(),
            |serialized| serialized.trim_matches('"').to_owned(),
        )
    }

    fn rendered_subject(&self) -> String {
        match self.subject {
            ReplayFailureSubject::Reservation(reservation_id) => {
                format!("reservation {reservation_id}")
            },
            ReplayFailureSubject::IncursionIncident(incident_id) => {
                format!("incursion incident {incident_id}")
            },
            ReplayFailureSubject::ForcedIntegrationPermit(permit_id) => {
                format!("forced-integration permit {permit_id}")
            },
        }
    }
}

macro_rules! declare_output_contract_metadata {
    (
        statuses {
            $(
                $(#[$status_meta:meta])*
                $status_variant:ident => ($status_wire:literal, $status_exit:ident);
            )+
        }
        reservation_replay_failures {
            $(
                $reservation_failure:ident => $reservation_failure_wire:literal;
            )+
        }
        incident_replay_failures {
            $(
                $incident_failure:ident => $incident_failure_wire:literal;
            )+
        }
        lifecycle_transition_replay_failures {
            $(
                $lifecycle_transition_failure:ident => $lifecycle_transition_failure_wire:literal;
            )+
        }
        permit_replay_failures {
            $(
                $permit_failure:ident => $permit_failure_wire:literal;
            )+
        }
    ) => {
        /// The status named in a JSON response.
        #[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
        #[schemars(rename = "output_status")]
        #[serde(rename_all = "snake_case")]
        pub(crate) enum OutputStatus {
            $($(#[$status_meta])* $status_variant,)+
        }

        /// The exact invariant that stopped reservation replay.
        #[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
        #[schemars(rename = "replay_failure_reason")]
        #[serde(rename_all = "snake_case")]
        pub(crate) enum ReplayFailureReason {
            $($reservation_failure,)+
            $($incident_failure,)+
            $($lifecycle_transition_failure,)+
            $($permit_failure,)+
        }

        impl From<(&Path, &ReservationReplayError)> for ReplayFailurePayload {
            fn from((path, error): (&Path, &ReservationReplayError)) -> Self {
                let (reason, subject) = match error {
                    $(
                        ReservationReplayError::$reservation_failure(reservation_id) => (
                            ReplayFailureReason::$reservation_failure,
                            ReplayFailureSubject::Reservation(*reservation_id),
                        ),
                    )+
                    $(
                        ReservationReplayError::$incident_failure(incident_id) => (
                            ReplayFailureReason::$incident_failure,
                            ReplayFailureSubject::IncursionIncident(*incident_id),
                        ),
                    )+
                    ReservationReplayError::InvalidLifecycleTransition(
                        reservation_id,
                        transition_failure,
                    ) => {
                        let reason = match transition_failure {
                            $(
                                LifecycleTransitionError::$lifecycle_transition_failure => {
                                    ReplayFailureReason::$lifecycle_transition_failure
                                },
                            )+
                        };
                        (reason, ReplayFailureSubject::Reservation(*reservation_id))
                    },
                };
                Self {
                    reason,
                    subject,
                    journal: path.display().to_string(),
                    effect: ReplayFailureEffect::HardStop,
                }
            }
        }

        impl From<(&Path, &ForcedIntegrationPermitReplayError)> for ReplayFailurePayload {
            fn from((path, error): (&Path, &ForcedIntegrationPermitReplayError)) -> Self {
                let (reason, permit_id) = match error {
                    $(
                        ForcedIntegrationPermitReplayError::$permit_failure(permit_id) => (
                            ReplayFailureReason::$permit_failure,
                            *permit_id,
                        ),
                    )+
                };
                Self {
                    reason,
                    subject: ReplayFailureSubject::ForcedIntegrationPermit(permit_id),
                    journal: path.display().to_string(),
                    effect: ReplayFailureEffect::HardStop,
                }
            }
        }
    };
}

declare_output_contract_metadata! {
    statuses {
        /// The verb parsed, but no engine stands behind it yet.
        Unimplemented => ("unimplemented", Clear);
        /// The headless board was projected from reconciled journal and repository facts.
        BoardReady => ("board_ready", Clear);
        /// Initialization created or verified the durable coordination resources.
        Initialized => ("initialized", Clear);
        /// Explicit repair rebuilt only the disposable journal projection.
        ProjectionRepaired => ("projection_repaired", Clear);
        /// Explicit compaction removed the journal's superseded merge extent observations, if any.
        JournalCompacted => ("journal_compacted", Clear);
        /// Confirmed reinitialization discarded the reviewed journal state.
        Reinitialized => ("reinitialized", Clear);
        /// The journal or its projection could not be safely read or published.
        LedgerUnreadable => ("ledger_unreadable", LedgerUnreadable);
        /// This repository has no berth configuration, so it is not participating in coordination.
        Unconfigured => ("unconfigured", LedgerUnreadable);
        /// The board was handed a terminal and the terminal failed.
        TerminalViewFailed => ("terminal_view_failed", TerminalViewFailed);
        /// An overlap-free edit check may proceed.
        Clear => ("clear", Clear);
        /// A new reservation was appended and published.
        Claimed => ("claimed", Clear);
        /// A `--defer` claim recorded its answers without acquiring a reservation.
        Answered => ("answered", Clear);
        /// Unreserved changed paths were added to a reservation.
        Widened => ("widened", Clear);
        /// A write entered a foreign edit-blocking reservation.
        Incursion => ("incursion", BlockedByOverlap);
        /// A widening gained a foreign blocker before its lock was acquired.
        DriftCollision => ("drift_collision", BlockedByOverlap);
        /// Unclaimed paths require an explicit reservation attribution.
        DriftAttributionRequired => ("drift_attribution_required", BlockedByOverlap);
        /// A completed drift run may take no scopes: another run occupies this worktree.
        ScopeAcquisitionRefused => ("scope_acquisition_refused", UsageError);
        /// Git holds this worktree's index lock, so drift did not compare it.
        GitOperationInProgress => ("git_operation_in_progress", Clear);
        /// Several active reservations are eligible, and no session mapping selects one.
        AmbiguousActiveRunReservations => ("ambiguous_active_run_reservations", BlockedByOverlap);
        /// Repository policy permits no additional live reservations.
        ReservationLimitReached => ("reservation_limit_reached", BlockedByOverlap);
        /// Repository policy permits no additional ordering edges.
        OrderingEdgeLimitReached => ("ordering_edge_limit_reached", BlockedByOrdering);
        /// One or more foreign reservations overlap the requested paths.
        BlockedByOverlap => ("blocked_by_overlap", BlockedByOverlap);
        /// A sequence answer points opposite to a live edge between a named holder and an
        /// earlier reservation of the same run and worktree, and the claim did not pass
        /// `--replace`.
        ContradictsLiveOrdering => ("contradicts_live_ordering", BlockedByOverlap);
        /// One or more ordering or deferral holds reject integration.
        BlockedByOrdering => ("blocked_by_ordering", BlockedByOrdering);
        /// The caller can correct the request and retry without repairing the ledger.
        InvalidInput => ("invalid_input", UsageError);
        /// Another mutation retained the ledger lock through the retry window.
        Contention => ("contention", BlockedByContention);
        /// A worktree with a reservation was not readable, moved or changed a requested file.
        HolderUnread => ("holder_unread", BlockedByContention);
        /// A `sequence` recorded one durable ordering edge.
        Sequenced => ("sequenced", Clear);
        /// The requested directed edge already exists.
        DuplicateOrderingEdge => ("duplicate_ordering_edge", BlockedByOrdering);
        /// The requested directed edge would make the graph cyclic.
        OrderingCycle => ("ordering_cycle", BlockedByOrdering);
        /// The reservation now has a protected checkpoint awaiting integration.
        Outstanding => ("outstanding", ReservationOpen);
        /// The reservation's integration target contains its integration evidence.
        Integrated => ("integrated", Clear);
        /// The reservation's integration target no longer contains previously verified evidence.
        TrunkRewritten => ("trunk_rewritten", ReservationOpen);
        /// Git could not resolve an object needed to verify integration.
        ObjectUnknown => ("object_unknown", ReservationUnjudged);
        /// A user-confirmed non-integration disposition ended the reservation.
        Released => ("released", Clear);
        /// A replacement worktree now owns surviving reservation work.
        Recovered => ("recovered", Clear);
        /// A still-live reservation recorded recent activity.
        Renewed => ("renewed", Clear);
        /// A live reservation now names a replacement integration target.
        Retargeted => ("retargeted", Clear);
        /// The current harness-session mapping was removed or was already absent.
        SessionMappingCleared => ("session_mapping_cleared", Clear);
        /// No harness-session identifier selected a mapping to remove.
        SessionMappingUnavailable => ("session_mapping_unavailable", UsageError);
        /// A user disposition answered one outstanding incursion incident.
        IncursionResolved => ("incursion_resolved", Clear);
    }
    reservation_replay_failures {
        DuplicateClaim => "duplicate_claim";
        UnknownReservation => "unknown_reservation";
        EmptyScopeSet => "empty_scope_set";
        WidenRequiresUnreleased => "widen_requires_unreleased";
        RevisionExhausted => "revision_exhausted";
        IntegrationProofSubjectRevisionExhausted => "integration_proof_subject_revision_exhausted";
        SnapshotStateMismatch => "snapshot_state_mismatch";
        RetargetRequiresUnreleased => "retarget_requires_unreleased";
        IntegratedReleaseWithoutEvidence => "integrated_release_without_evidence";
        ActiveEvidenceRevalidation => "active_evidence_revalidation";
        ActiveScopedPatchComparison => "active_scoped_patch_comparison";
        IntegrationProofSubjectMismatch => "integration_proof_subject_mismatch";
        DecisionHasNoGitEvidence => "decision_has_no_git_evidence";
        MissingProtectedTip => "missing_protected_tip";
        MissingTrunkSnapshot => "missing_trunk_snapshot";
        WorktreeRelocationMismatch => "worktree_relocation_mismatch";
        WorktreeRebindingMismatch => "worktree_rebinding_mismatch";
        InvalidReplacementDisposition => "invalid_replacement_disposition";
    }
    incident_replay_failures {
        DuplicateIncursionIncident => "duplicate_incursion_incident";
        UnknownIncursionIncident => "unknown_incursion_incident";
        IncursionIncidentAlreadyResolved => "incursion_incident_already_resolved";
    }
    lifecycle_transition_replay_failures {
        CheckpointRequiresActive => "checkpoint_requires_active";
        ResnapshotRequiresOutstanding => "resnapshot_requires_outstanding";
        ReleaseRequiresCheckpoint => "release_requires_checkpoint";
        AlreadyReleased => "already_released";
        SupersededDispositionMismatch => "superseded_disposition_mismatch";
        ReplacementRequiresRelease => "replacement_requires_release";
    }
    permit_replay_failures {
        DuplicatePermit => "duplicate_permit";
        UnknownPermit => "unknown_permit";
        AlreadyConsumed => "already_consumed";
        ReservationMismatch => "reservation_mismatch";
    }
}

/// A complete reconciliation supplies notices even when the release transaction fails.
pub(crate) enum ReleasePassNotices {
    Incomplete,
    Complete {
        unread_targets: Vec<String>,
        local_only:     Vec<String>,
        kept_work:      Vec<String>,
    },
}

impl ReleasePassNotices {
    /// Replace failed reads after a complete pass. Keep each release notice once.
    pub(crate) fn publish(self, second: Self, output: OutputEnvelope) -> OutputEnvelope {
        let mut targets = Vec::new();
        let mut local = Vec::new();
        let mut kept_work = Vec::new();
        for notices in [self, second] {
            if let Self::Complete {
                unread_targets,
                local_only,
                kept_work: messages,
            } = notices
            {
                targets.clear();
                append_distinct(&mut targets, unread_targets);
                append_distinct(&mut local, local_only);
                append_distinct(&mut kept_work, messages);
            }
        }
        targets.extend(local);
        output
            .with_target_notices(targets)
            .with_kept_work(kept_work)
    }
}

fn append_distinct(notices: &mut Vec<String>, additions: Vec<String>) {
    for notice in additions {
        if !notices.contains(&notice) {
            notices.push(notice);
        }
    }
}

/// Information that one release pass supplies for the final message only.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum CheckpointDetail {
    #[default]
    None,
    /// The mutation lock was busy.
    BusyLedger,
    /// The checkpoint accepted these files outside the reservation.
    AcceptedFiles(String),
    Ended(String),
    EndedWithoutEvidence {
        outcome:    String,
        diagnostic: String,
    },
    /// Git could not judge the commit even though the holder has pending files.
    Unjudged(String),
}

fn ended_detail(
    id: ReservationId,
    disposition: &ReleaseDisposition,
    evidence: &IntegrationEvidenceStatus,
    diagnostic: &ReleaseDiagnostic,
) -> CheckpointDetail {
    let outcome = release_outcome(disposition);
    if matches!(evidence, IntegrationEvidenceStatus::ObjectUnknown) {
        CheckpointDetail::EndedWithoutEvidence {
            outcome,
            diagnostic: diagnostic.recovery(id),
        }
    } else {
        CheckpointDetail::Ended(outcome)
    }
}

/// Structured facts and additive alerts returned inside the typed payload field.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "output_payload")]
struct OutputPayload {
    /// The verb-keyed result whose serialized `kind` and `data` layout is stable.
    #[serde(flatten)]
    facts:                     OutputFacts,
    /// Durable coordination alerts relevant to this response.
    #[serde(default)]
    alerts:                    Vec<Alert>,
    /// Ownership findings that prevent a release checkpoint.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    checkpoint_ownership:      Vec<CheckpointOwnershipFinding>,
    /// What `release` knows about its reservation. Every `release` response states it.
    #[serde(flatten, default, skip_serializing_if = "Option::is_none")]
    release_reservation_state: Option<ReleaseReservationState>,
}

/// What `release` knows about the reservation when it returns.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "release_reservation_state")]
#[serde(tag = "reservation_state", rename_all = "snake_case")]
pub(crate) enum ReleaseReservationState {
    /// This command ended the reservation, or the reservation ended after this command saved a
    /// checkpoint.
    EndedNow,
    /// The command found a recorded release.
    AlreadyEnded,
    /// The reservation is still open.
    Open {
        /// Why Berth cannot judge the reservation. Exit code 9 always has it.
        #[serde(
            rename = "cause",
            default,
            skip_serializing_if = "ReservationJudgment::is_judged"
        )]
        #[schemars(with = "Option<UnjudgedCause>")]
        reservation_judgment: ReservationJudgment,
    },
    /// The command failed and does not know the state. The ledger can already have the release.
    Unknown,
    /// No reservation has the requested ID.
    NotFound,
}

impl ReleaseReservationState {
    /// An open reservation that Berth can judge.
    pub(crate) const OPEN: Self = Self::Open {
        reservation_judgment: ReservationJudgment::Judged,
    };
}

/// Whether Berth can judge an open reservation.
///
/// JSON has only the [`UnjudgedCause`], so a [`Self::Judged`] reservation has no `cause` field.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(from = "Option<UnjudgedCause>", into = "Option<UnjudgedCause>")]
pub(crate) enum ReservationJudgment {
    /// Berth can judge the reservation.
    #[default]
    Judged,
    /// This cause prevents the judgment.
    Unjudged(UnjudgedCause),
}

impl ReservationJudgment {
    const fn is_judged(&self) -> bool { matches!(self, Self::Judged) }
}

impl From<Option<UnjudgedCause>> for ReservationJudgment {
    fn from(unjudged_cause: Option<UnjudgedCause>) -> Self {
        unjudged_cause.map_or(Self::Judged, Self::Unjudged)
    }
}

impl From<ReservationJudgment> for Option<UnjudgedCause> {
    fn from(reservation_judgment: ReservationJudgment) -> Self {
        match reservation_judgment {
            ReservationJudgment::Judged => None,
            ReservationJudgment::Unjudged(unjudged_cause) => Some(unjudged_cause),
        }
    }
}

/// The state of the reservation after a release that finished. It selects the [`BerthExit`].
enum FinishedRelease {
    /// This command ended the reservation, or the reservation ended after this command saved a
    /// checkpoint.
    EndedNow,
    /// The command found a recorded release.
    AlreadyEnded,
    /// The reservation is still open.
    Open,
    /// Berth cannot judge the open reservation.
    Unjudged(UnjudgedCause),
}

impl FinishedRelease {
    const fn exit_code(&self) -> BerthExit {
        match self {
            Self::EndedNow | Self::AlreadyEnded => BerthExit::Clear,
            Self::Open => BerthExit::ReservationOpen,
            Self::Unjudged(_) => BerthExit::ReservationUnjudged,
        }
    }
}

impl From<FinishedRelease> for ReleaseReservationState {
    fn from(finished_release: FinishedRelease) -> Self {
        match finished_release {
            FinishedRelease::EndedNow => Self::EndedNow,
            FinishedRelease::AlreadyEnded => Self::AlreadyEnded,
            FinishedRelease::Open => Self::OPEN,
            FinishedRelease::Unjudged(unjudged_cause) => Self::Open {
                reservation_judgment: ReservationJudgment::Unjudged(unjudged_cause),
            },
        }
    }
}

/// Why Berth cannot judge an open reservation.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "unjudged_cause")]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum UnjudgedCause {
    /// Berth cannot read the holder worktree.
    HolderUnavailable {
        /// The folder of the holder worktree.
        holder_path: CanonicalWorktreeRoot,
    },
    /// The integration target lacks a current cover.
    TargetUncovered {
        /// The branch that lacks the cover.
        target: IntegrationTarget,
    },
    /// Git confirmed that a required object is absent.
    ObjectMissing {
        /// The absent object.
        #[schemars(with = "String")]
        object_id: GitObjectId,
    },
    /// Git gave no conclusive answer.
    GitInconclusive {
        /// What Git or the ledger reported.
        detail: String,
    },
}

/// Where the refusal explains how to recover a protected path.
#[derive(Clone, Copy)]
pub(crate) enum ProtectedPathAdvice {
    PerPath,
    OpenOwner,
    Numbered,
    /// The refusal text already names each path and its step.
    Stated,
}

/// Evidence that prevents a release checkpoint.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "checkpoint_ownership_finding")]
#[serde(untagged)]
pub(crate) enum CheckpointOwnershipFinding {
    Path(CheckpointOwnershipPath),
    Foreign(CheckpointForeignWorkFinding),
}

/// Evidence that a checkpoint would include another checkout's unlanded work.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "checkpoint_foreign_work_finding")]
#[serde(tag = "check", rename_all = "snake_case")]
pub(crate) enum CheckpointForeignWorkFinding {
    ForeignWork {
        commit:         GitObjectId,
        reservation_id: ReservationId,
    },
}

/// One path that prevents the checkpoint proof.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "checkpoint_ownership_path")]
pub(crate) struct CheckpointOwnershipPath {
    pub(crate) path:    ReservationScopePath,
    pub(crate) commit:  GitObjectId,
    #[serde(flatten)]
    pub(crate) check:   CheckpointOwnershipCheck,
    pub(crate) command: String,
}

/// Structured facts that correspond to the response's verb.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "output_facts")]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
enum OutputFacts {
    /// The operation failed before it could establish any durable facts.
    NoFacts,
    /// A typed invariant violation stopped append-only journal replay.
    ReplayFailure(ReplayFailurePayload),
    /// Facts returned by `init`.
    Init(InitializationPayload),
    /// Facts returned by `init --repair-projection`.
    ProjectionRepair(ProjectionRepairPayload),
    /// Facts returned by `init --compact-journal`.
    JournalCompaction(JournalCompactionPayload),
    /// Facts returned by confirmed journal reinitialization.
    Reinitialize(ReinitializationPayload),
    /// Facts returned by the headless reservation board.
    Board(Box<BoardModel>),
    /// One reservation's lifecycle or a typed unknown-id rejection.
    Reservation(ReservationLifecycleQueryPayload),
    /// The locked first-touch reservation-selection result.
    FirstTouchReservationSelection(FirstTouchReservationSelectionPayload),
    /// Facts returned by `check`.
    Check(CheckPayload),
    /// Facts returned by `claim`.
    Claim(ClaimPayload),
    /// Facts returned by `drift`.
    Drift(DriftOutcome),
    /// Facts returned by `release`.
    Release(ReleasePayload),
    /// Facts returned by `sequence`.
    Sequence(SequencePayload),
    /// Facts returned by `integrate`.
    Integrate(IntegrationPayload),
    /// Facts returned by a recovery decision.
    Resolve(ResolvePayload),
    /// Facts returned by a renewal.
    Renew(RenewPayload),
    /// Facts returned by `retarget`.
    Retarget(RetargetPayload),
    /// Facts returned by coordination identity management.
    Identity(IdentityPayload),
    /// A shared coordination identity rejection returned by any validating command.
    CoordinationIdentity(CoordinationIdentityRejection),
}

#[cfg(test)]
pub(crate) fn output_facts_schema() -> Schema { schemars::schema_for!(OutputFacts) }

/// The resources an `init` call created or left intact.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "initialization_payload")]
struct InitializationPayload {
    /// Whether initialization created the journal or found an existing one.
    ledger:         InitializationResource,
    /// Whether initialization created the config or left an existing file intact.
    configuration:  InitializationResource,
    /// Whether every registered managed hook is now in force.
    hooks:          Vec<InitializedManagedHook>,
    /// Newly reserved worktrees, pending enrollment overlaps, and candidate failures.
    #[serde(default)]
    enrollment:     WorktreeEnrollmentReport,
    /// Legacy reservations assigned the repository trunk by this invocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    targets_pinned: Option<TargetsPinnedPayload>,
}

/// Legacy claims converted to durable repository-trunk targets by `init`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
struct TargetsPinnedPayload {
    target:       IntegrationTarget,
    reservations: Vec<ReservationId>,
}

/// One integration branch and the commit observed when it was selected.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct TargetView {
    #[serde(rename = "ref")]
    reference:  IntegrationTarget,
    short_name: String,
    source:     TargetViewSource,
    commit:     String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fallback:   Option<TargetFallback>,
}

/// The source of a target in a command response.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum TargetViewSource {
    ClaimArgument,
    BranchConfiguration,
    RepositoryTrunk,
    Unrecorded,
}

impl TargetView {
    /// Report the commit observed during this reconciliation pass.
    pub(crate) fn with_observed_commit(mut self, commit: String) -> Self {
        self.commit = commit;
        self
    }
    /// Display a target committed by a new claim.
    pub(crate) fn from_claim(target: &ClaimTarget, commit: &TrunkObservationAtClaim) -> Self {
        let commit = match commit {
            TrunkObservationAtClaim::Resolved(commit) => commit.to_string(),
            TrunkObservationAtClaim::UnresolvedReference { .. } => "unresolved".to_owned(),
        };
        Self::new(
            &target.target,
            target.source,
            commit,
            target.fallback().wire_fallback(),
        )
    }

    /// Display a target selected by an explicit retarget operation.
    pub(crate) fn retargeted(target: &IntegrationTarget, commit: &GitObjectId) -> Self {
        Self::new(
            target,
            TargetSource::ClaimArgument,
            commit.to_string(),
            None,
        )
    }

    /// Display a replayed claim, including legacy claims awaiting a pin.
    pub(crate) fn from_recorded(
        target: &RecordedTarget,
        repository_trunk: &IntegrationTarget,
        snapshot: &IntegrationTrunkSnapshot,
    ) -> Self {
        let commit = match snapshot {
            IntegrationTrunkSnapshot::AtClaim(TrunkObservationAtClaim::Resolved(commit))
            | IntegrationTrunkSnapshot::AtCheckpoint(commit) => commit.to_string(),
            IntegrationTrunkSnapshot::AtClaim(TrunkObservationAtClaim::UnresolvedReference {
                ..
            }) => "unresolved".to_owned(),
        };
        match target {
            RecordedTarget::Recorded {
                target,
                source,
                fallback,
            } => Self::new(target, *source, commit, fallback.wire_fallback()),
            RecordedTarget::Unrecorded => Self {
                reference: repository_trunk.clone(),
                short_name: repository_trunk.short_name().to_owned(),
                source: TargetViewSource::Unrecorded,
                commit,
                fallback: None,
            },
        }
    }

    fn new(
        target: &IntegrationTarget,
        source: TargetSource,
        commit: String,
        fallback: Option<TargetFallback>,
    ) -> Self {
        let source = match source {
            TargetSource::ClaimArgument => TargetViewSource::ClaimArgument,
            TargetSource::BranchConfiguration => TargetViewSource::BranchConfiguration,
            TargetSource::RepositoryTrunk => TargetViewSource::RepositoryTrunk,
        };
        Self {
            reference: target.clone(),
            short_name: target.short_name().to_owned(),
            source,
            commit,
            fallback,
        }
    }
}

/// Result of replacing a reservation's integration branch.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
struct RetargetPayload {
    reservation_id: ReservationId,
    target:         TargetView,
}

/// The activation result for one hook in the managed-hook registry.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "initialized_managed_hook")]
struct InitializedManagedHook {
    /// The git hook name from the managed-hook registry.
    name:       String,
    /// Whether the hook will run and how initialization reached that state.
    activation: ManagedHookActivation,
}

/// Whether one managed hook will run after initialization.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "managed_hook_activation")]
#[serde(tag = "status", rename_all = "snake_case")]
enum ManagedHookActivation {
    /// The managed hook is installed and executable.
    Active {
        /// Whether this call installed or retained the managed script.
        installation: ActiveHookInstallation,
    },
    /// The managed hook is not in force.
    Inactive {
        /// Why initialization could not activate this hook.
        reason: ManagedHookInactivity,
    },
}

/// How an active managed hook reached its current state.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "active_hook_installation")]
#[serde(rename_all = "snake_case")]
enum ActiveHookInstallation {
    /// This initialization call created the hook.
    Installed,
    /// This initialization call retained or refreshed the managed hook.
    Current,
}

/// Why a managed hook is not in force after initialization.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "managed_hook_inactivity")]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ManagedHookInactivity {
    /// An unrelated hook still owns the hook name.
    PreservedUnmanaged,
    /// Filesystem or git access prevented hook installation.
    InstallationFailed {
        /// The error returned while installing this hook.
        diagnostic: String,
    },
}

/// The explicit guarantee reported after rebuilding the disposable projection.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "projection_repair_payload")]
struct ProjectionRepairPayload {
    /// The only file this operation rebuilt.
    projection: RepairedProjection,
    /// The journal mutation guarantee of explicit projection repair.
    journal:    ProjectionRepairJournalEffect,
}

/// What explicit journal compaction removed.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "journal_compaction_payload")]
#[serde(tag = "status", rename_all = "snake_case")]
enum JournalCompactionPayload {
    /// No merge extent observation is superseded, so `journal.ndjson` remained byte-identical.
    NothingToCompact,
    /// `journal.ndjson` was rewritten without its superseded merge extent observations; every
    /// other record is unchanged and in order.
    Compacted {
        /// The superseded merge extent observations removed.
        removed:    JournalRecordsPayload,
        /// The records the compacted journal holds.
        remaining:  JournalRecordsPayload,
        /// The same records for each journal operation, the operation with the most bytes first.
        operations: Vec<JournalOperationRecordsPayload>,
    },
}

/// The journal records of one operation that a compaction removed and kept.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "journal_operation_records")]
struct JournalOperationRecordsPayload {
    /// The `op` value of the records.
    operation: String,
    /// The records removed.
    removed:   JournalRecordsPayload,
    /// The records the compacted journal holds.
    remaining: JournalRecordsPayload,
}

/// A number of journal records and their byte length, newlines included.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "journal_records")]
struct JournalRecordsPayload {
    /// The number of records.
    records: u64,
    /// The byte length of the records.
    bytes:   u64,
}

impl From<JournalRecords> for JournalRecordsPayload {
    fn from(records: JournalRecords) -> Self {
        Self {
            records: records.records,
            bytes:   records.bytes,
        }
    }
}

/// The exact destructive effect of confirmed ledger reinitialization.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "reinitialization_payload")]
struct ReinitializationPayload {
    /// The journal bytes discarded after confirmation.
    discarded_bytes:              u64,
    /// The newline-terminated records present before truncation.
    discarded_complete_records:   u64,
    /// Environment bypass markers retained outside the unreadable journal.
    pending_environment_bypasses: u64,
}

/// The disposable projection rebuilt by explicit repair.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "repaired_projection")]
#[serde(rename_all = "snake_case")]
enum RepairedProjection {
    /// `reservations.json` was derived again from complete journal facts.
    ReservationsJsonRebuilt,
}

/// Whether explicit projection repair changed journal truth.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "projection_repair_journal_effect")]
#[serde(rename_all = "snake_case")]
enum ProjectionRepairJournalEffect {
    /// `journal.ndjson` remained byte-identical.
    Unchanged,
}

/// The result of selecting one reservation independently of board placement.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "reservation_lifecycle_query")]
#[serde(untagged)]
pub(crate) enum ReservationLifecycleQueryPayload {
    /// The selected reservation's current lifecycle and extents.
    Snapshot(Box<ReservationReportSnapshot>),
    /// A typed caller-correctable rejection.
    Rejected(ReservationLifecycleQueryRejection),
}

/// One reservation's lifecycle and protection, independent of its board placement.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct ReservationReportSnapshot {
    /// The reservation selected by the caller.
    pub(crate) reservation_id:  ReservationId,
    /// Its point-in-time lifecycle reading.
    pub(crate) lifecycle:       ReservationLifecycleSnapshot,
    /// The run's effective editing scope, independent of branch integration.
    pub(crate) race_extent:     RaceExtent,
    /// The live branch surface, its evidence retained on failure, or the record kept at release.
    pub(crate) merge_extent:    EffectiveMergeExtent,
    /// Declared ordering edges naming either endpoint, waiting or settled.
    pub(crate) ordering_edges:  Vec<ReservationOrderingEdge>,
    /// Every live overlap answer naming this reservation.
    pub(crate) overlap_answers: Vec<RecordedOverlapAnswer>,
}

/// Why a named reservation lifecycle query was rejected.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "reservation_lifecycle_query_rejection")]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum ReservationLifecycleQueryRejection {
    /// No retained reservation has this non-recyclable identity.
    UnknownReservation {
        /// The reservation identity supplied by the caller.
        reservation_id: ReservationId,
    },
}

impl ReservationLifecycleQueryRejection {
    const fn reservation_id(self) -> ReservationId {
        match self {
            Self::UnknownReservation { reservation_id } => reservation_id,
        }
    }
}

/// The initialization outcome for one durable resource.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "initialization_resource")]
#[serde(rename_all = "snake_case")]
enum InitializationResource {
    /// This initialization call created the resource.
    Created,
    /// This initialization call retained an existing resource unchanged.
    Existing,
}

/// Typed outcomes returned by the target integration gate.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "integration_payload")]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum IntegrationPayload {
    /// The selected reservation entered its judging branch after a clear decision.
    Integrated {
        /// The reservation whose protected work entered its judging branch.
        reservation_id: ReservationId,
        /// The local branch moved by this integration.
        target:         IntegrationTarget,
        /// The target object against which the update was validated.
        #[schemars(with = "String")]
        previous:       GitObjectId,
        /// The new target object installed by the update.
        #[schemars(with = "String")]
        proposed:       GitObjectId,
        /// The journal generation validated under the decision lock.
        generation:     ProjectionGeneration,
        /// How gate policy treated the update.
        gate:           IntegratedGateOutcome,
    },
    /// Enforcing policy refused an out-of-order update.
    Blocked {
        /// The reservation the caller asked to integrate.
        reservation_id: ReservationId,
        /// The local branch this decision would move.
        target:         IntegrationTarget,
        /// The journal generation validated under the decision lock.
        generation:     ProjectionGeneration,
        /// Every exact hold that prevented integration.
        violations:     Vec<IntegrationViolation>,
    },
    /// Caller identity named a coordination run that no longer owns active work.
    Rejected {
        /// The semantic reason integration could not select active work.
        reason: CoordinationIdentityRejection,
    },
}

/// How a successful integration related to current gate policy.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "integrated_gate_outcome")]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum IntegratedGateOutcome {
    /// No integration constraint held the reservation.
    Clear,
    /// Observe-only policy logged holds that enforcing mode would reject.
    Observed {
        /// The holds reported without rejecting the update.
        violations: Vec<IntegrationViolation>,
    },
    /// A one-use permit was issued and consumed by the update.
    Forced {
        /// The durable permit identity.
        permit_id:           ForcedIntegrationPermitId,
        /// The exact holds the user chose to skip.
        skipped_holds:       SkippedIntegrationHoldSet,
        /// Holds on other entering reservations reported by observe-only policy.
        observed_violations: Vec<IntegrationViolation>,
    },
}

/// Typed outcomes returned by `resolve`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "resolve_payload")]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum ResolvePayload {
    /// This invocation appended the requested incursion disposition.
    RecordedNow {
        /// The reservation whose drift produced the incident.
        reservation_id: ReservationId,
        /// The incident answered by this invocation.
        #[schemars(with = "String")]
        incident_id:    IncursionIncidentId,
    },
    /// This worktree coordination run had already appended the disposition.
    AlreadyRecordedBySameCoordinationActor {
        /// The reservation whose drift produced the incident.
        reservation_id: ReservationId,
        /// The incident already answered by this coordination actor.
        #[schemars(with = "String")]
        incident_id:    IncursionIncidentId,
    },
    /// Another worktree coordination run had already appended the disposition.
    AlreadyRecordedByDifferentCoordinationActor {
        /// The reservation whose drift produced the incident.
        reservation_id:                ReservationId,
        /// The incident already answered by another coordination actor.
        #[schemars(with = "String")]
        incident_id:                   IncursionIncidentId,
        /// The worktree identity recorded on the resolution event.
        resolving_worktree_id:         WorktreeId,
        /// The coordination run recorded on the resolution event.
        resolving_coordination_run_id: CoordinationRunId,
        /// The journal append that answered the incident.
        resolution_event_id:           EventId,
        /// When the disposition was recorded.
        #[schemars(with = "String")]
        resolved_at:                   RecordedAt,
    },
    /// A user disposition answered every incident outstanding for one reservation.
    EveryIncursionResolved {
        /// The reservation whose drift produced the incidents.
        reservation_id: ReservationId,
        /// Every incident answered by the appended dispositions.
        #[schemars(with = "Vec<String>")]
        incident_ids:   Vec<IncursionIncidentId>,
    },
    /// Surviving work moved to a replacement worktree identity.
    Recovered {
        /// The reservation whose holder changed.
        reservation_id: ReservationId,
        /// The opaque identity of the replacement worktree.
        worktree_id:    WorktreeId,
    },
    /// A user-confirmed terminal disposition resolved the reservation.
    Released {
        /// The reservation that received the disposition.
        reservation_id:              ReservationId,
        /// The recorded disposition or replacement disposition.
        disposition:                 ReleaseDisposition,
        /// Whether the harness session mapping retired this reservation.
        session_mapping_publication: SessionIdentityMappingPublication,
    },
}

/// Typed facts returned by `renew`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "renew_payload")]
struct RenewPayload {
    /// The reservation whose activity timestamp advanced.
    reservation_id: ReservationId,
}

/// Typed outcomes returned by `identity`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "identity_payload")]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum IdentityPayload {
    /// The current harness session's mapping was removed.
    SessionMappingRemoved,
    /// The current harness session had no stored mapping.
    SessionMappingAlreadyAbsent,
    /// The process supplied no usable harness session identifier.
    CurrentSessionUnavailable,
}

impl From<CurrentSessionMappingRemoval> for IdentityPayload {
    fn from(removal: CurrentSessionMappingRemoval) -> Self {
        match removal {
            CurrentSessionMappingRemoval::Removed => Self::SessionMappingRemoved,
            CurrentSessionMappingRemoval::AlreadyAbsent => Self::SessionMappingAlreadyAbsent,
            CurrentSessionMappingRemoval::CurrentSessionUnavailable => {
                Self::CurrentSessionUnavailable
            },
        }
    }
}

/// Typed outcomes returned by `claim`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "claim_payload")]
#[serde(tag = "status", rename_all = "snake_case")]
enum ClaimPayload {
    /// An explicit claim continued an existing reservation.
    Acquired {
        /// Recorded identity and publication of the selected reservation.
        acquisition: ReservationAcquisition,
        /// Requested scopes retained by the selected reservation, or answer-only scopes.
        scopes:      ReservationScopeSet,
    },
    /// A reservation was appended with this minimal antichain.
    Claimed {
        /// The newly issued reservation identity.
        reservation_id:              ReservationId,
        /// The integration branch recorded by the claim.
        target:                      TargetView,
        /// The coordination run that owns the appended reservation.
        coordination_run_id:         CoordinationRunId,
        /// The exact durable footprint.
        scopes:                      ReservationScopeSet,
        /// Whether the worktree marker records `coordination_run_id`.
        marker_publication:          CoordinationRunMarkerPublication,
        /// Whether the harness session mapping reflects this claim.
        session_mapping_publication: SessionIdentityMappingPublication,
    },
    /// A `--defer` claim, or an unanswered one under the repository's default answer, answered
    /// every holder of the requested paths and reserved nothing.
    Answered {
        /// The acting run's oldest active reservation in this worktree, which a `--defer` answer
        /// holds against each blocker at integration and the default answer holds against none;
        /// absent when the run held none, so nothing is held.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reservation_id: Option<ReservationId>,
        /// Every holder the answer named, in ascending order.
        #[schemars(with = "Vec<String>")]
        blockers:       WireOrderedReservationIds,
        /// The paths the answers authorize this worktree to edit.
        scopes:         ReservationScopeSet,
    },
    /// Foreign holders prevented the append.
    Blocked {
        /// Every holder whose live scopes intersected the request.
        conflicts: Vec<ReservationConflict>,
        /// The configured session that chooses the answer, when the repository names one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approver:  Option<OverlapApprover>,
    },
    /// The sequence answer points opposite to live edges between its holders and earlier
    /// reservations of the same run and worktree; `--replace` retires them.
    ContradictsLiveOrdering {
        /// Each contradicted edge, the earlier reservation at one endpoint, and the holder at the
        /// other.
        contradicted: Vec<ContradictedOrdering>,
    },
    /// Repository policy rejected another live reservation.
    ReservationLimitReached {
        /// The configured maximum number of nonterminal reservations.
        maximum: u32,
    },
    /// Repository policy rejected another claim-time ordering edge.
    OrderingEdgeLimitReached {
        /// The configured maximum number of durable ordering edges.
        maximum: u32,
    },
}

/// Typed outcomes returned by `sequence`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "sequence_payload")]
#[serde(tag = "status", rename_all = "snake_case")]
enum SequencePayload {
    /// One durable edge was appended by resolving a prior deferral.
    Sequenced {
        /// The complete replayable edge record.
        edge:      OrderingEdge,
        /// The edge state derived from the preceding repository snapshot.
        readiness: EdgeReadiness,
    },
    /// The locked graph rejected the requested relationship.
    Rejected {
        /// The requested predecessor.
        first:  ReservationId,
        /// The requested successor.
        then:   ReservationId,
        /// The semantic reason no edge was appended.
        reason: SequenceRejectionKind,
    },
}

/// A stable semantic rejection returned by `sequence`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "sequence_rejection_kind")]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum SequenceRejectionKind {
    /// At least one endpoint does not name a retained reservation.
    UnknownEndpoint {
        /// The missing reservation.
        reservation_id: ReservationId,
    },
    /// One reservation was supplied as both endpoints.
    SameEndpoint,
    /// The exact directed edge already exists.
    Duplicate,
    /// The proposed edge would create a directed cycle.
    Cycle,
    /// An endpoint has ended and no unresolved defer answer joins the endpoints.
    TerminalEndpoint {
        /// The ended reservation.
        reservation_id: ReservationId,
    },
    /// Both endpoint directions contain defer answers.
    AmbiguousDeferral,
    /// Repository policy permits no additional ordering edge.
    OrderingEdgeLimitReached {
        /// The configured durable edge maximum.
        maximum: u32,
    },
}

impl From<EdgeDeclarationRejection> for SequenceRejectionKind {
    fn from(rejection: EdgeDeclarationRejection) -> Self {
        match rejection {
            EdgeDeclarationRejection::UnknownEndpoint(reservation_id) => {
                Self::UnknownEndpoint { reservation_id }
            },
            EdgeDeclarationRejection::SameEndpoint => Self::SameEndpoint,
            EdgeDeclarationRejection::Duplicate => Self::Duplicate,
            EdgeDeclarationRejection::Cycle(_) => Self::Cycle,
            EdgeDeclarationRejection::TerminalEndpoint(reservation_id) => {
                Self::TerminalEndpoint { reservation_id }
            },
            EdgeDeclarationRejection::AmbiguousDeferral => Self::AmbiguousDeferral,
        }
    }
}

impl SequenceRejectionKind {
    fn blocked_by(&self, first: ReservationId, then: ReservationId) -> Vec<ReservationId> {
        match self {
            Self::Duplicate => vec![first],
            Self::Cycle => vec![then],
            Self::UnknownEndpoint { .. }
            | Self::SameEndpoint
            | Self::TerminalEndpoint { .. }
            | Self::AmbiguousDeferral
            | Self::OrderingEdgeLimitReached { .. } => Vec::new(),
        }
    }

    fn response(
        &self,
        first: ReservationId,
        then: ReservationId,
    ) -> (OutputStatus, BerthExit, String) {
        let (status, exit, message) = match self {
            Self::Duplicate => (
                OutputStatus::DuplicateOrderingEdge,
                BerthExit::BlockedByOrdering,
                format!("Ordering edge {first} before {then} already exists."),
            ),
            Self::Cycle => (
                OutputStatus::OrderingCycle,
                BerthExit::BlockedByOrdering,
                format!("Ordering edge {first} before {then} would create a cycle."),
            ),
            Self::OrderingEdgeLimitReached { maximum } => (
                OutputStatus::OrderingEdgeLimitReached,
                BerthExit::BlockedByOrdering,
                format!(
                    "Cannot order {first} before {then}. The configured limit is {maximum} ordering edges."
                ),
            ),
            Self::UnknownEndpoint { reservation_id } => (
                OutputStatus::InvalidInput,
                BerthExit::UsageError,
                format!("Reservation {reservation_id} does not exist."),
            ),
            Self::SameEndpoint => (
                OutputStatus::InvalidInput,
                BerthExit::UsageError,
                format!(
                    "Cannot order reservation {first} before itself. An ordering edge requires two different reservations."
                ),
            ),
            Self::TerminalEndpoint { reservation_id } => (
                OutputStatus::InvalidInput,
                BerthExit::UsageError,
                format!(
                    "Reservation {reservation_id} has ended; sequence orders an ended reservation only to resolve an unresolved defer answer."
                ),
            ),
            Self::AmbiguousDeferral => (
                OutputStatus::InvalidInput,
                BerthExit::UsageError,
                format!("Reservations {first} and {then} recorded deferrals in both directions."),
            ),
        };
        (status, exit, format!("{message} {REVIEW_ORDER}"))
    }
}

/// Whether the successful claim also published its worktree run marker.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "coordination_run_marker_publication")]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum CoordinationRunMarkerPublication {
    /// The marker now identifies the run that owns the appended claim.
    Published,
    /// The claim is durable, but the marker could not be updated.
    Unavailable {
        /// The marker publication failure.
        #[schemars(length(min = 1))]
        diagnostic: String,
    },
}

/// Typed outcomes returned by `check`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "check_payload")]
#[serde(tag = "status", rename_all = "snake_case")]
enum CheckPayload {
    /// No foreign live reservation overlaps the requested paths.
    Clear {
        /// The minimal exact-file antichain evaluated by the hook.
        scopes:      ReservationScopeSet,
        /// The complete first-touch result that permits the edit.
        acquisition: ReservationAcquisition,
        /// Every holder the repository's default answer authorized this edit against, with no
        /// integration order recorded; absent when no foreign holder overlapped.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(with = "Option<Vec<String>>")]
        answered:    Option<WireOrderedReservationIds>,
    },
    /// Foreign holders block one or more requested paths.
    Blocked {
        /// The minimal exact-file antichain evaluated by the hook.
        scopes:    ReservationScopeSet,
        /// Every holder whose live scopes intersected the request.
        conflicts: Vec<ReservationConflict>,
        /// The configured session that chooses the answer, when the repository names one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approver:  Option<OverlapApprover>,
    },
    /// Repository policy prevents another phase reservation from being opened.
    ReservationLimitReached {
        /// The configured maximum live reservation count.
        maximum: u32,
    },
}

/// Typed outcomes returned when first-touch validation must select an active reservation.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "first_touch_reservation_selection_payload")]
#[serde(tag = "status", rename_all = "snake_case")]
enum FirstTouchReservationSelectionPayload {
    /// No usable session mapping distinguishes several eligible active reservations.
    AmbiguousActiveRunReservations {
        /// Every eligible reservation id in ascending deterministic order.
        #[schemars(with = "Vec<String>")]
        candidate_reservation_ids: WireOrderedReservationIds,
    },
}

/// Detail for the release message only. The journal still records `ObjectUnknown`.
#[derive(Debug)]
pub(crate) enum ReleaseDiagnostic {
    /// The evidence needs no failure message.
    Conclusive,
    /// The holder cannot supply the merge extent.
    HolderUnavailable(CanonicalWorktreeRoot),
    /// The saved commits cannot explain all the work of the removed holder.
    RemovedHolderWithKeptWork {
        root:  CanonicalWorktreeRoot,
        paths: String,
    },
    /// Another observation failed.
    ExtentUnavailable(PendingPathsUnavailableCause),
    /// The object reader confirmed the missing ID.
    MissingObject(GitObjectId),
    MissingWitnessWithUnreadTip {
        witness: GitObjectId,
        failure: String,
    },
    /// Git could not verify integration.
    GitFailure(String),
}

impl ReleaseDiagnostic {
    /// What Berth reports when no failure explains the missing judgment.
    const UNVERIFIED_INTEGRATION: &str = "Berth could not verify integration";

    /// Name what prevents the judgment of an open reservation.
    fn unjudged_cause(&self) -> UnjudgedCause {
        match self {
            Self::HolderUnavailable(root) => UnjudgedCause::HolderUnavailable {
                holder_path: root.clone(),
            },
            Self::RemovedHolderWithKeptWork { paths, .. } => UnjudgedCause::GitInconclusive {
                detail: MergeExtent::kept_work_detail(paths),
            },
            Self::MissingObject(oid) | Self::MissingWitnessWithUnreadTip { witness: oid, .. } => {
                UnjudgedCause::ObjectMissing {
                    object_id: oid.clone(),
                }
            },
            Self::ExtentUnavailable(cause) => UnjudgedCause::GitInconclusive {
                detail: cause.to_string(),
            },
            Self::GitFailure(error) => UnjudgedCause::GitInconclusive {
                detail: error.clone(),
            },
            Self::Conclusive => UnjudgedCause::GitInconclusive {
                detail: Self::UNVERIFIED_INTEGRATION.to_owned(),
            },
        }
    }

    /// Name the cause of an inconclusive comparison and the next command.
    fn message(&self, id: ReservationId, state: &str) -> String {
        let recovery = self.recovery(id);
        format!("Reservation {id} {state}. {recovery}")
    }

    /// Give the cause and the next command after the reservation state.
    pub(crate) fn recovery(&self, id: ReservationId) -> String {
        let detail = match self {
            Self::RemovedHolderWithKeptWork { root, paths } => {
                let detail = MergeExtent::kept_work_detail(paths);
                let steps = Reservation::absent_holder_recovery_steps(id);
                return format!("The holder worktree {root} is gone. {detail} {steps}");
            },
            Self::HolderUnavailable(root) => format!(
                "Berth cannot derive the merge extent because the holder worktree {root} is unavailable. Berth cannot verify its remaining edits. Restore access to the holder worktree."
            ),
            Self::ExtentUnavailable(cause) => {
                format!("Berth cannot verify the remaining edits because {cause}.")
            },
            Self::MissingWitnessWithUnreadTip { witness, failure } => {
                format!(
                    "Git object {witness} is missing. {failure} Restore the missing Git objects."
                )
            },
            Self::MissingObject(oid) => {
                format!("Git object {oid} is missing. Restore the missing Git objects.")
            },
            Self::GitFailure(error) => Self::no_known_missing_object(error.trim_end_matches('.')),
            Self::Conclusive => Self::no_known_missing_object(Self::UNVERIFIED_INTEGRATION),
        };
        format!("{detail}{}", Self::retry_step(id))
    }

    fn retry_step(id: ReservationId) -> String { format!(" Run `cargo-berth release {id}` again.") }

    /// State `reason`, and that Git names no missing object.
    fn no_known_missing_object(reason: &str) -> String {
        format!("{reason}. No Git object is known to be missing.")
    }
}

/// Where a removed holder has work after its saved commit.
pub(crate) enum LaterWorkSource {
    /// The claim branch.
    Branch(FullRefName),
    /// A commit that the journal records and that is not the tip of the claim branch.
    Commit(GitObjectId),
}

impl Display for LaterWorkSource {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Branch(branch) => write!(formatter, "{branch}"),
            Self::Commit(commit) => write!(formatter, "commit {commit}"),
        }
    }
}

/// The files that differ between the branch that judges a reservation and the holder worktree.
pub(crate) struct PendingFiles {
    /// The ref that supplies the proof, such as `origin/main` or `main`.
    reference: String,
    /// Each file that differs.
    paths:     Vec<ReservationScopePath>,
    /// The files in `paths` that the reservation holds or accepted.
    own:       Vec<ReservationScopePath>,
}

impl PendingFiles {
    pub(crate) fn new(
        reference: String,
        paths: Vec<ReservationScopePath>,
        is_own: impl Fn(&ReservationScopePath) -> bool,
    ) -> Self {
        let own = paths.iter().filter(|path| is_own(path)).cloned().collect();
        Self {
            reference,
            paths,
            own,
        }
    }

    /// Whether a file of the reservation differs.
    pub(crate) const fn has_own(&self) -> bool { !self.own.is_empty() }

    /// Count the files that are not files of the reservation.
    fn other_files(&self) -> Option<String> {
        let reference = &self.reference;
        match self.paths.len() - self.own.len() {
            0 => None,
            1 => Some(format!(
                "1 other file differs between {reference} and the holder worktree."
            )),
            count => Some(format!(
                "{count} other files differ between {reference} and the holder worktree."
            )),
        }
    }

    /// List the differences at the checkpoint before the integration check.
    fn differences(&self, commit: &GitObjectId) -> String {
        let mut text = String::new();
        if self.has_own() {
            let _ = write!(
                text,
                " Files that differ from {} ({}): {}.",
                self.reference,
                short_object_id(commit),
                joined_paths(&self.own)
            );
        }
        if let Some(other_files) = self.other_files() {
            let _ = write!(text, " {other_files}");
        }
        text
    }
}

/// Which part of an open release gives the next step.
#[derive(Clone, Copy)]
pub(crate) enum ReleaseNextStep {
    /// Give the usual commands for the outcome and its files.
    Outcome,
    /// Keep the facts and let the notice give the commands.
    Notice,
}

/// Where the release explains why the reservation stays open.
pub(crate) enum OpenReservationReason {
    /// The message gives the reason and the next step.
    Inline(String),
    /// The rewrite notice asks the user to repeat the release.
    RewriteNotice,
}

/// The branch that judges an open reservation, and its commit.
pub(crate) enum JudgedBranch {
    /// The recorded target exists.
    RecordedTarget {
        target: IntegrationTarget,
        commit: GitObjectId,
    },
    /// The recorded target does not exist, so the trunk judges the reservation.
    TrunkInPlaceOf {
        missing: IntegrationTarget,
        commit:  GitObjectId,
    },
}

impl JudgedBranch {
    /// Name the branch and its commit. `reference` is the ref that supplies the proof.
    fn open_message(&self, reservation_id: ReservationId, reference: &str) -> String {
        match self {
            Self::RecordedTarget { target, commit } => format!(
                "Reservation {reservation_id} remains outstanding: its recorded target is {}, judged at {reference} ({}).",
                target.short_name(),
                short_object_id(commit)
            ),
            Self::TrunkInPlaceOf { missing, commit } => format!(
                "Reservation {reservation_id} remains outstanding. Its recorded target {} does not exist, so {reference} at {} judges it.",
                missing.short_name(),
                short_object_id(commit)
            ),
        }
    }
}

/// Why release has no current list of pending paths.
#[derive(Debug)]
pub(crate) enum PendingPathsUnavailableCause {
    /// The ledger has no merge extent observation for this reservation.
    MergeExtentNotDerived,
    /// The latest merge extent observation failed.
    MergeExtentObservationFailed { failure: String },
}

impl Display for PendingPathsUnavailableCause {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::MergeExtentNotDerived => {
                formatter.write_str("the ledger has no merge extent observation")
            },
            Self::MergeExtentObservationFailed { failure } => {
                write!(formatter, "the merge extent observation failed: {failure}")
            },
        }
    }
}

/// Typed state transitions and evidence results returned by `release`.
///
/// A target branch that no longer resolves is judged by trunk instead, and `trunk` in these wire
/// names means whichever branch judged the reservation.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "release_payload")]
#[serde(tag = "status", rename_all = "snake_case")]
enum ReleasePayload {
    /// Current reservation paths still contain uncommitted or unintegrated work.
    Outstanding {
        reservation_id: ReservationId,
        pending_paths:  Vec<ReservationScopePath>,
        marker:         CoordinationRunMarkerRetirement,
    },
    /// Integration is proved, but the present target lacks a fresh cover.
    TargetUncovered {
        reservation_id: ReservationId,
        target:         IntegrationTarget,
    },
    /// The local data shows a merge, but this command did not confirm it at the remote.
    TargetUnread {
        reservation_id: ReservationId,
        target:         IntegrationTarget,
        reason:         UnreadTargetReason,
    },
    /// An active reservation recorded its first protected checkpoint.
    Checkpointed {
        /// Paths observed to contain uncommitted or unintegrated work.
        pending_paths:               Vec<ReservationScopePath>,
        /// The reservation that changed state.
        reservation_id:              ReservationId,
        /// The fixed commit retained for integration checks.
        protected_tip:               ProtectedReservationTip,
        /// The integration-target commit observed at checkpoint.
        #[schemars(with = "String")]
        trunk_oid:                   GitObjectId,
        /// What happened to the worktree coordination-run marker.
        marker:                      CoordinationRunMarkerRetirement,
        /// Whether the harness session mapping retired this reservation.
        session_mapping_publication: SessionIdentityMappingPublication,
    },
    /// An active reservation checkpointed without a fresh observation of its pending paths.
    CheckpointedPendingPathsUnavailable {
        /// The reservation that changed state.
        reservation_id:              ReservationId,
        /// The fixed commit retained for integration checks.
        protected_tip:               ProtectedReservationTip,
        /// The integration-target commit observed at checkpoint.
        #[schemars(with = "String")]
        trunk_oid:                   GitObjectId,
        /// What happened to the worktree coordination-run marker.
        marker:                      CoordinationRunMarkerRetirement,
        /// Whether the harness session mapping retired this reservation.
        session_mapping_publication: SessionIdentityMappingPublication,
    },
    /// A rebased outstanding reservation replaced its protected checkpoint.
    Resnapshotted {
        /// Paths still needing integration after replacing the checkpoint.
        pending_paths:  Vec<ReservationScopePath>,
        /// The reservation that changed state.
        reservation_id: ReservationId,
        /// The replacement fixed commit.
        protected_tip:  ProtectedReservationTip,
        /// The integration-target commit observed with the replacement.
        #[schemars(with = "String")]
        trunk_oid:      GitObjectId,
        /// What happened to the worktree coordination-run marker.
        marker:         CoordinationRunMarkerRetirement,
    },
    /// An outstanding reservation replaced its checkpoint without observing pending paths.
    ResnapshottedPendingPathsUnavailable {
        /// The reservation that changed state.
        reservation_id: ReservationId,
        /// The replacement fixed commit.
        protected_tip:  ProtectedReservationTip,
        /// The integration-target commit observed with the replacement.
        #[schemars(with = "String")]
        trunk_oid:      GitObjectId,
        /// What happened to the worktree coordination-run marker.
        marker:         CoordinationRunMarkerRetirement,
    },
    /// A point-in-time git result was appended for hook-safe replay.
    EvidenceRevalidated {
        /// The reservation whose evidence was checked.
        reservation_id: ReservationId,
        /// What the reservation's integration target proves.
        evidence:       IntegrationEvidenceStatus,
        /// The files of the reservation, reserved or accepted, that the target does not have or
        /// can lack. Absent when the reservation ended, when the evidence is not `not_integrated`,
        /// and when Git cannot compare the files.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pending_paths:  Option<Vec<ReservationScopePath>>,
        /// What happened to the worktree coordination-run marker.
        marker:         CoordinationRunMarkerRetirement,
    },
    /// A release ran against a reservation that already carried its disposition.
    AlreadySettled {
        /// The reservation that was already settled.
        reservation_id: ReservationId,
        /// The disposition it already retains.
        disposition:    ReleaseDisposition,
        /// What the reservation's integration target still proves about it. Absent when Git cannot
        /// verify the disposition.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        evidence:       Option<IntegrationEvidenceStatus>,
    },
    /// A verified or user-confirmed disposition was appended.
    Released {
        /// The reservation that received the disposition.
        reservation_id:              ReservationId,
        /// The retained terminal disposition.
        disposition:                 ReleaseDisposition,
        /// What happened to the worktree coordination-run marker.
        marker:                      CoordinationRunMarkerRetirement,
        /// Whether the harness session mapping retired this reservation.
        session_mapping_publication: SessionIdentityMappingPublication,
    },
}

impl ReleasePayload {
    const fn evidence_revalidated(
        reservation_id: ReservationId,
        evidence: IntegrationEvidenceStatus,
        marker: CoordinationRunMarkerRetirement,
    ) -> Self {
        Self::EvidenceRevalidated {
            reservation_id,
            evidence,
            pending_paths: None,
            marker,
        }
    }

    const fn reservation_id(&self) -> ReservationId {
        match self {
            Self::Outstanding { reservation_id, .. }
            | Self::TargetUncovered { reservation_id, .. }
            | Self::TargetUnread { reservation_id, .. }
            | Self::Checkpointed { reservation_id, .. }
            | Self::CheckpointedPendingPathsUnavailable { reservation_id, .. }
            | Self::Resnapshotted { reservation_id, .. }
            | Self::ResnapshottedPendingPathsUnavailable { reservation_id, .. }
            | Self::EvidenceRevalidated { reservation_id, .. }
            | Self::AlreadySettled { reservation_id, .. }
            | Self::Released { reservation_id, .. } => *reservation_id,
        }
    }

    const fn output_status(&self) -> OutputStatus {
        match self {
            Self::Outstanding { .. }
            | Self::TargetUncovered { .. }
            | Self::TargetUnread { .. }
            | Self::Checkpointed { .. }
            | Self::CheckpointedPendingPathsUnavailable { .. }
            | Self::Resnapshotted { .. }
            | Self::ResnapshottedPendingPathsUnavailable { .. } => OutputStatus::Outstanding,
            Self::EvidenceRevalidated { evidence, .. }
            | Self::AlreadySettled {
                evidence: Some(evidence),
                ..
            } => integration_evidence_status(evidence),
            Self::AlreadySettled {
                evidence: None,
                disposition,
                ..
            }
            | Self::Released { disposition, .. } => release_disposition_status(disposition),
        }
    }
}

/// Report what the integration target currently proves, whatever disposition the reservation
/// retains.
const fn integration_evidence_status(evidence: &IntegrationEvidenceStatus) -> OutputStatus {
    match evidence {
        IntegrationEvidenceStatus::Integrated { .. } => OutputStatus::Integrated,
        IntegrationEvidenceStatus::NotIntegrated => OutputStatus::Outstanding,
        IntegrationEvidenceStatus::TrunkRewritten => OutputStatus::TrunkRewritten,
        IntegrationEvidenceStatus::ObjectUnknown => OutputStatus::ObjectUnknown,
    }
}

fn lost_integration_message(
    reservation_id: ReservationId,
    disposition: &ReleaseDisposition,
    evidence: &IntegrationEvidenceStatus,
    target: &IntegrationTarget,
    work_commit: &GitObjectId,
) -> Option<String> {
    let status = match evidence {
        IntegrationEvidenceStatus::TrunkRewritten => "trunk_rewritten",
        IntegrationEvidenceStatus::NotIntegrated => "not_integrated",
        IntegrationEvidenceStatus::Integrated { .. } | IntegrationEvidenceStatus::ObjectUnknown => {
            return None;
        },
    };
    let commit = match disposition.revalidation_subject() {
        ReleaseRevalidationSubject::ProtectedTip => work_commit,
        ReleaseRevalidationSubject::RewrittenIntegration(witness) => witness.as_ref(),
        ReleaseRevalidationSubject::None => return None,
    };
    let target = target.reference().as_str();
    Some(format!(
        "Reservation {reservation_id} was already released. Integration evidence is now lost ({status}). Recorded target {target} lacks commit {commit}. Restore the commit to the target. Run cargo-berth release {reservation_id} again."
    ))
}

fn release_outcome(disposition: &ReleaseDisposition) -> String {
    match disposition {
        ReleaseDisposition::Integrated => "The work reached its integration target".to_owned(),
        ReleaseDisposition::RewrittenIntegration(commit) => {
            format!("Commit {} contains the rewritten work", commit.as_ref())
        },
        ReleaseDisposition::UnchangedScopes(evidence) => format!(
            "The reserved paths match target commit {}",
            evidence.target_commit()
        ),
        ReleaseDisposition::KeptOnBranch(reason) => {
            format!("The release kept the work: {reason}")
        },
        ReleaseDisposition::Abandoned(reason) => format!("The owner abandoned the work: {reason}"),
        ReleaseDisposition::RetiredOrphan(reason) => {
            format!("cargo-berth retired the orphaned reservation: {reason}")
        },
    }
}

fn recorded_release_summary(id: ReservationId, disposition: &ReleaseDisposition) -> String {
    format!(
        "Reservation {id} was already released. {}.",
        release_outcome(disposition)
    )
}

fn already_released_message(id: ReservationId, disposition: &ReleaseDisposition) -> String {
    let summary = recorded_release_summary(id, disposition);
    format!(
        "{summary} This release changed nothing. Run `cargo-berth board --reservation {id} --json` to inspect the disposition."
    )
}

pub(crate) fn joined_paths(paths: &[ReservationScopePath]) -> String {
    paths
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Name the commands for work that landed without a proof, and for work that does not land.
fn unproved_work_exits(reservation_id: ReservationId) -> String {
    format!(
        "If a commit of the target has the work of all files of the reservation, run `cargo-berth resolve {reservation_id} --integrated-as <commit>`. If the owner dropped the work, or if later work replaced it and each file of the reservation is on the target with its final content, run `cargo-berth release {reservation_id} --abandon --why <why>`. This command ends the protection of all files of the reservation."
    )
}

/// Name the command that ends the reservation when the target has its files.
fn release_after_landing(reservation_id: ReservationId) -> String {
    format!("When the files are there, run `cargo-berth release {reservation_id}`.")
}

fn release_message(id: ReservationId, disposition: &ReleaseDisposition) -> String {
    format!(
        "Reservation {id} released. {}.",
        release_outcome(disposition)
    )
}

const fn release_disposition_status(disposition: &ReleaseDisposition) -> OutputStatus {
    match disposition {
        ReleaseDisposition::Integrated | ReleaseDisposition::RewrittenIntegration(_) => {
            OutputStatus::Integrated
        },
        ReleaseDisposition::Abandoned(_)
        | ReleaseDisposition::RetiredOrphan(_)
        | ReleaseDisposition::KeptOnBranch(_)
        | ReleaseDisposition::UnchangedScopes(_) => OutputStatus::Released,
    }
}

/// The ordinary-release decision for the worktree coordination-run marker.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "coordination_run_marker_retirement")]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum CoordinationRunMarkerRetirement {
    /// The marker still named this run and was removed.
    Removed,
    /// No marker existed when release checked it.
    AlreadyAbsent,
    /// Release skipped marker removal because this run has another active reservation.
    PreservedForActiveReservation,
    /// A newer run owns the marker.
    PreservedDifferentRun,
    /// The stateful check ran outside the reservation's holder worktree.
    PreservedDifferentWorktree,
    /// A malformed marker remains for phase-5 reconciliation.
    PreservedMalformed,
    /// The release fact is durable, but marker access failed.
    Unavailable {
        /// The marker filesystem diagnostic.
        diagnostic: String,
    },
}

fn ordering_cycle_message(cycle: &OrderingCycle) -> String {
    format!(
        "The requested ordering would create cycle {cycle}. No ordering was recorded. {REVIEW_ORDER}"
    )
}

fn ordering_refusal_presentation(message: &str) -> EnvelopePresentation {
    engine_result_presentation(
        "cargo-berth did not record the requested ordering.",
        message,
    )
}

impl OutputEnvelope {
    /// Return the process exit status selected by the engine.
    pub(crate) const fn exit_code(&self) -> BerthExit { self.exit_code }

    /// Return how the drift check of this response ended.
    pub(crate) const fn drift_check_end(&self) -> DriftCheckEnd {
        match &self.payload.facts {
            OutputFacts::Drift(DriftOutcome::Checked(report))
                if report.file_judgment.withheld() =>
            {
                DriftCheckEnd::ClaimRefused
            },
            OutputFacts::Drift(DriftOutcome::Checked(report)) => match &report.scope_acquisition {
                DriftScopeAcquisition::Permitted => DriftCheckEnd::Completed,
                DriftScopeAcquisition::RefusedToSecondRun { .. } => DriftCheckEnd::ClaimRefused,
            },
            OutputFacts::CoordinationIdentity(
                CoordinationIdentityRejection::SessionWorktreeMismatch(_),
            ) => DriftCheckEnd::WorktreeMismatch,
            _ => DriftCheckEnd::NotCompleted,
        }
    }

    /// The warnings at the start of the detail that survive a session start.
    /// An unchecked file or commit and any maintenance follow these warnings.
    pub(crate) fn mismatch_warnings(&self) -> Vec<String> {
        let OutputFacts::CoordinationIdentity(
            reason @ CoordinationIdentityRejection::SessionWorktreeMismatch(rejection),
        ) = &self.payload.facts
        else {
            return Vec::new();
        };
        if !rejection.leaves_work_unchecked() {
            return Vec::new();
        }
        let block = presentation::coordination_identity_block(
            "",
            reason.wire_kind(),
            &rejection.mismatch_warning(),
        );
        let mut warnings = vec![block.detail];
        let files = rejection.unclaimed_files_warning();
        if !files.is_empty() {
            warnings.push(files);
        }
        warnings
    }

    /// `presentation::coordination_identity_block` adds a prefix on the first line.
    /// `with_maintenance_rendering` appends maintenance after the message.
    pub(crate) fn mismatch_reasons(&self, first_new_line: usize) -> Vec<String> {
        if let OutputFacts::CoordinationIdentity(
            CoordinationIdentityRejection::SessionWorktreeMismatch(rejection),
        ) = &self.payload.facts
            && rejection.leaves_work_unchecked()
            && first_new_line < self.message.split('\n').count()
        {
            return rejection.work_reasons();
        }
        Vec::new()
    }

    /// This notice applies to each failed read, even if the reader saw it before.
    pub(crate) fn drift_holder_notice(&self) -> Option<&str> {
        let OutputFacts::Drift(DriftOutcome::Checked(report)) = &self.payload.facts else {
            return (self.status == OutputStatus::HolderUnread).then_some(self.message.as_str());
        };
        report.file_judgment.notice()
    }

    /// Return the run that acquired coverage for a successful check.
    pub(crate) const fn checked_run(&self) -> Option<CoordinationRunId> {
        match &self.payload.facts {
            OutputFacts::Check(CheckPayload::Clear { acquisition, .. }) => {
                Some(acquisition.coordination_run_id)
            },
            _ => None,
        }
    }

    /// Render the output selected by the engine, including deferred maintenance.
    pub(crate) fn presentation(&self) -> EnvelopePresentation { self.published_presentation() }

    /// Build the response for a verb that has no engine behind it yet.
    #[cfg(test)]
    fn unimplemented(command_verb: CommandVerb) -> Self {
        Self {
            output_contract_version:   OUTPUT_CONTRACT_VERSION,
            checkpoint_detail:         CheckpointDetail::None,
            maintenance_notice:        MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb:                      command_verb,
            status:                    OutputStatus::Unimplemented,
            exit_code:                 BerthExit::Clear,
            reservations:              Vec::new(),
            blocked_by:                Vec::new(),
            message:                   UNIMPLEMENTED_MESSAGE.to_owned(),
            presentation:              EnvelopePresentation::NotProvided,
            payload:                   OutputPayload::pending(command_verb),
        }
    }

    /// Build a successful headless board response without requiring a terminal.
    pub(crate) fn board(
        board: BoardModel,
        alert_routing: &AlertRouting,
        rendering: BoardReportRendering,
    ) -> Self {
        let reservations = board.reservation_ids().into_vec();
        let presentation = board.envelope_presentation(alert_routing, rendering);
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Board,
            status: OutputStatus::BoardReady,
            exit_code: BerthExit::Clear,
            reservations,
            blocked_by: Vec::new(),
            message: BOARD_READY_MESSAGE.to_owned(),
            presentation,
            payload: OutputPayload::from_facts(OutputFacts::Board(Box::new(board))),
        }
    }

    /// Build a placement-independent response with the reservation's lifecycle and extents.
    pub(crate) fn reservation_lifecycle(snapshot: ReservationReportSnapshot) -> Self {
        let reservation_id = snapshot.reservation_id;
        let presentation = board::reservation_lifecycle_presentation(&snapshot);
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Board,
            status: OutputStatus::BoardReady,
            exit_code: BerthExit::Clear,
            reservations: vec![reservation_id],
            blocked_by: Vec::new(),
            message: format!("Reservation {reservation_id} lifecycle was read."),
            presentation,
            payload: OutputPayload::from_facts(OutputFacts::Reservation(
                ReservationLifecycleQueryPayload::Snapshot(Box::new(snapshot)),
            )),
        }
    }

    /// Build a typed rejection for an unknown reservation lifecycle query.
    pub(crate) fn reservation_lifecycle_query_rejected(
        rejection: ReservationLifecycleQueryRejection,
    ) -> Self {
        let reservation_id = rejection.reservation_id();
        Self {
            output_contract_version:   OUTPUT_CONTRACT_VERSION,
            checkpoint_detail:         CheckpointDetail::None,
            maintenance_notice:        MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb:                      CommandVerb::Board,
            status:                    OutputStatus::InvalidInput,
            exit_code:                 BerthExit::UsageError,
            reservations:              vec![reservation_id],
            blocked_by:                Vec::new(),
            message:                   format!(
                "Reservation {reservation_id} does not exist. {LIST_RESERVATIONS}"
            ),
            presentation:              EnvelopePresentation::NotProvided,
            payload:                   OutputPayload::from_facts(OutputFacts::Reservation(
                ReservationLifecycleQueryPayload::Rejected(rejection),
            )),
        }
    }

    /// Build a successful board response after the terminal view could not open.
    pub(crate) fn board_with_terminal_view_opening_failure(
        board: BoardModel,
        alert_routing: &AlertRouting,
        rendering: BoardReportRendering,
        directory: &Path,
        diagnostic: &str,
    ) -> Self {
        let mut output_envelope = Self::board(board, alert_routing, rendering);
        output_envelope
            .message
            .push_str(&Self::terminal_opening_notice(directory, diagnostic));
        output_envelope
    }

    fn terminal_opening_notice(directory: &Path, diagnostic: &str) -> String {
        format!(
            "\nCannot open the terminal board at {}: {diagnostic}. Run `cargo-berth board --json` instead.",
            directory.display()
        )
    }

    /// Build an internal-failure response after the terminal board was visible.
    pub(crate) fn terminal_view_failed_after_board_opened(
        directory: &Path,
        diagnostic: &str,
    ) -> Self {
        Self {
            output_contract_version:   OUTPUT_CONTRACT_VERSION,
            checkpoint_detail:         CheckpointDetail::None,
            maintenance_notice:        MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb:                      CommandVerb::Board,
            status:                    OutputStatus::TerminalViewFailed,
            exit_code:                 BerthExit::TerminalViewFailed,
            reservations:              Vec::new(),
            blocked_by:                Vec::new(),
            message:                   format!(
                "The terminal board at {} failed after it opened: {diagnostic}. Run `cargo-berth board --json` instead.",
                directory.display()
            ),
            presentation:              EnvelopePresentation::NotProvided,
            payload:                   OutputPayload::from_facts(OutputFacts::NoFacts),
        }
    }

    /// Report initialization and any worktrees that could not enroll.
    pub(crate) fn initialized(
        initialization: LedgerInitialization,
        hook_installations: &[ManagedHookInstallation],
        enrollment: WorktreeEnrollmentReport,
        targets_pinned: Option<(IntegrationTarget, Vec<ReservationId>)>,
    ) -> Self {
        let hooks = hook_installations
            .iter()
            .map(InitializedManagedHook::from)
            .collect::<Vec<_>>();
        let message = initialization_message(&hooks, &enrollment);
        let limit_reached = enrollment.reservation_limit_reached();
        let facts = OutputFacts::Init(InitializationPayload {
            ledger: initialization.ledger.into(),
            configuration: initialization.configuration.into(),
            hooks,
            enrollment,
            targets_pinned: targets_pinned.map(|(target, reservations)| TargetsPinnedPayload {
                target,
                reservations,
            }),
        });
        if limit_reached {
            return Self::limit_response(
                CommandVerb::Init,
                message,
                EnvelopePresentation::NotProvided,
                facts,
            );
        }
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Init,
            status: OutputStatus::Initialized,
            exit_code: BerthExit::Clear,
            reservations: Vec::new(),
            blocked_by: Vec::new(),
            message,
            presentation: EnvelopePresentation::NotProvided,
            payload: OutputPayload::from_facts(facts),
        }
    }

    /// Build the successful response for an explicit projection-only repair.
    pub(crate) fn projection_repaired() -> Self {
        Self {
            output_contract_version:   OUTPUT_CONTRACT_VERSION,
            checkpoint_detail:         CheckpointDetail::None,
            maintenance_notice:        MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb:                      CommandVerb::Init,
            status:                    OutputStatus::ProjectionRepaired,
            exit_code:                 BerthExit::Clear,
            reservations:              Vec::new(),
            blocked_by:                Vec::new(),
            message:                   PROJECTION_REPAIRED_MESSAGE.to_owned(),
            presentation:              EnvelopePresentation::NotProvided,
            payload:                   OutputPayload::from_facts(OutputFacts::ProjectionRepair(
                ProjectionRepairPayload {
                    projection: RepairedProjection::ReservationsJsonRebuilt,
                    journal:    ProjectionRepairJournalEffect::Unchanged,
                },
            )),
        }
    }

    /// Name the retired relationship and the claim that originally journalled it.
    pub(crate) fn ordering_cycle_repaired(repair: OrderingCycleRepair) -> Self {
        let message = match repair {
            OrderingCycleRepair::AlreadyAcyclic => {
                "Ordering edges are acyclic; the journal is unchanged.".to_owned()
            },
            OrderingCycleRepair::Retired {
                edge,
                declaration,
                claim,
                retirement_event_id,
            } => {
                let declaration_kind = match declaration.operation {
                    JournalOperation::Claim { .. } => "claim",
                    JournalOperation::Widen { .. } => "widen",
                    JournalOperation::Answer { .. } => "answer",
                    JournalOperation::Sequence { .. } => "sequence",
                    JournalOperation::ResolveDefer { .. } => "defer resolution",
                    _ => "ordering declaration",
                };
                let origin = match claim {
                    OrderingClaimOrigin::Claim {
                        reservation_id,
                        event_id,
                    } => {
                        format!("reservation {reservation_id} (original claim record {event_id})")
                    },
                    OrderingClaimOrigin::Standalone => {
                        "a standalone ordering declaration".to_owned()
                    },
                };
                format!(
                    "Retired cycle-closing edge {} ({} -> {}), added by {origin} in {declaration_kind} journal record {}; retirement record {retirement_event_id}. Every reservation and every other edge is preserved.",
                    edge.edge_id,
                    edge.predecessor,
                    edge.successor,
                    declaration.event_id(),
                )
            },
        };
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Init,
            status: OutputStatus::Clear,
            exit_code: BerthExit::Clear,
            reservations: Vec::new(),
            blocked_by: Vec::new(),
            message,
            presentation: EnvelopePresentation::NotProvided,
            payload: OutputPayload::from_facts(OutputFacts::NoFacts),
        }
    }

    /// Build the successful response for an explicit journal compaction.
    pub(crate) fn journal_compacted(compaction: JournalCompaction) -> Self {
        let (message, payload) = match compaction {
            JournalCompaction::NothingToCompact => (
                JOURNAL_NOTHING_TO_COMPACT_MESSAGE.to_owned(),
                JournalCompactionPayload::NothingToCompact,
            ),
            JournalCompaction::Compacted {
                removed,
                remaining,
                operations,
            } => (
                format!(
                    "Compacted the journal: removed {} superseded or expired record(s) ({} bytes); {} record(s) ({} bytes) remain.",
                    removed.records, removed.bytes, remaining.records, remaining.bytes
                ),
                JournalCompactionPayload::Compacted {
                    removed:    removed.into(),
                    remaining:  remaining.into(),
                    operations: operations
                        .into_iter()
                        .map(|operation| JournalOperationRecordsPayload {
                            operation: operation.operation,
                            removed:   operation.removed.into(),
                            remaining: operation.remaining.into(),
                        })
                        .collect(),
                },
            ),
        };
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Init,
            status: OutputStatus::JournalCompacted,
            exit_code: BerthExit::Clear,
            reservations: Vec::new(),
            blocked_by: Vec::new(),
            message,
            presentation: EnvelopePresentation::NotProvided,
            payload: OutputPayload::from_facts(OutputFacts::JournalCompaction(payload)),
        }
    }

    /// Build a successful trunk update after its locked gate decision.
    pub(crate) fn integrated(integration_payload: IntegrationPayload) -> Self {
        let IntegrationPayload::Integrated {
            reservation_id,
            gate,
            ..
        } = &integration_payload
        else {
            return Self::invalid_input(
                CommandVerb::Integrate,
                "an integrated response requires an integrated payload",
            );
        };
        let (policy, violations): (_, &[IntegrationViolation]) = match gate {
            IntegratedGateOutcome::Clear => ("the ordering gate was clear", &[]),
            IntegratedGateOutcome::Observed { violations } => {
                ("observe-only policy reported an ordering hold", violations)
            },
            IntegratedGateOutcome::Forced {
                permit_id,
                observed_violations,
                ..
            } => {
                let mut message = format!(
                    "Integrated reservation {reservation_id} using one-use permit {permit_id}."
                );
                append_replaced_tips(&mut message, observed_violations);
                let summary = format!("cargo-berth integrated reservation {reservation_id}.");
                let presentation = engine_result_presentation(&summary, &message);
                return Self {
                    output_contract_version: OUTPUT_CONTRACT_VERSION,
                    checkpoint_detail: CheckpointDetail::None,
                    maintenance_notice: MaintenanceNotice::None,
                    automatic_release_notices: Vec::new(),
                    verb: CommandVerb::Integrate,
                    status: OutputStatus::Integrated,
                    exit_code: BerthExit::Clear,
                    reservations: vec![*reservation_id],
                    blocked_by: Vec::new(),
                    message,
                    presentation,
                    payload: OutputPayload::from_facts(OutputFacts::Integrate(integration_payload)),
                };
            },
        };
        let mut message = format!("Integrated reservation {reservation_id}; {policy}.");
        append_replaced_tips(&mut message, violations);
        let summary = format!("cargo-berth integrated reservation {reservation_id}.");
        let presentation = engine_result_presentation(&summary, &message);
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Integrate,
            status: OutputStatus::Integrated,
            exit_code: BerthExit::Clear,
            reservations: vec![*reservation_id],
            blocked_by: Vec::new(),
            message,
            presentation,
            payload: OutputPayload::from_facts(OutputFacts::Integrate(integration_payload)),
        }
    }

    /// Build an enforcing gate denial with complete reservation and recovery context.
    pub(crate) fn integration_blocked(
        reservation_id: ReservationId,
        target: &IntegrationTarget,
        generation: ProjectionGeneration,
        violations: Vec<IntegrationViolation>,
    ) -> Self {
        let blocked_by = integration_blockers(&violations).into_vec();
        let message = integration_blocked_message(
            reservation_id,
            target,
            &violations,
            IntegrationPathListing::Listed,
        );
        let summary = format!("cargo-berth refused integration for reservation {reservation_id}.");
        let presentation = engine_result_presentation(&summary, &message);
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Integrate,
            status: OutputStatus::BlockedByOrdering,
            exit_code: BerthExit::BlockedByOrdering,
            reservations: vec![reservation_id],
            blocked_by,
            message,
            presentation,
            payload: OutputPayload::from_facts(OutputFacts::Integrate(
                IntegrationPayload::Blocked {
                    reservation_id,
                    target: target.clone(),
                    generation,
                    violations,
                },
            )),
        }
    }

    /// Build the result of confirmed journal reinitialization.
    pub(crate) fn reinitialized(
        discarded_bytes: u64,
        discarded_complete_records: u64,
        pending_environment_bypasses: u64,
    ) -> Self {
        Self {
            output_contract_version:   OUTPUT_CONTRACT_VERSION,
            checkpoint_detail:         CheckpointDetail::None,
            maintenance_notice:        MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb:                      CommandVerb::Init,
            status:                    OutputStatus::Reinitialized,
            exit_code:                 BerthExit::Clear,
            reservations:              Vec::new(),
            blocked_by:                Vec::new(),
            message:                   format!(
                "Reinitialized cargo-berth after confirmed order review; discarded {discarded_bytes} journal bytes across {discarded_complete_records} complete record(s). {pending_environment_bypasses} environment bypass marker(s) remain reportable."
            ),
            presentation:              EnvelopePresentation::NotProvided,
            payload:                   OutputPayload::from_facts(OutputFacts::Reinitialize(
                ReinitializationPayload {
                    discarded_bytes,
                    discarded_complete_records,
                    pending_environment_bypasses,
                },
            )),
        }
    }

    /// Give each transaction failure the same status across commands.
    pub(crate) fn transaction_error(verb: CommandVerb, error: &LedgerTransactionError) -> Self {
        match error {
            LedgerTransactionError::ProposedOrderingCycle(..) => {
                Self::ordering_refusal(verb, format!("{error}. {REVIEW_ORDER}"))
            },
            LedgerTransactionError::LedgerUnreadable(error) => Self::ledger_error(verb, error),
            LedgerTransactionError::LockContention(_) => Self::contention(
                verb,
                &format!(
                    "{error} After the lock clears, run `cargo-berth board --json` to check the ledger."
                ),
            ).with_checkpoint_detail(CheckpointDetail::BusyLedger),
            LedgerTransactionError::CorrectableInput(error) => {
                Self::invalid_input(verb, &error.to_string())
            },
            LedgerTransactionError::DerivedRecordTooLarge { .. } => {
                Self::ledger_unreadable(verb, error)
            },
        }
    }

    /// Build a ledger-unreadable response without adding a new process outcome.
    pub(crate) fn ledger_unreadable(
        command_verb: CommandVerb,
        error: &(dyn std::error::Error + 'static),
    ) -> Self {
        Self::ledger_unreadable_stated_as(command_verb, error, LedgerReadFailureAudience::All)
    }

    /// Build the same response, choosing whether a harness hook states it.
    ///
    /// The wire fields do not vary with the audience: a caller reading `status`,
    /// `exit_code` or `message` sees one answer however the failure was reached. Only
    /// the presentation varies, because only the presentation decides whether a hook
    /// puts a sentence in front of a user who did not ask a question.
    fn ledger_unreadable_stated_as(
        command_verb: CommandVerb,
        error: &(dyn std::error::Error + 'static),
        audience: LedgerReadFailureAudience,
    ) -> Self {
        let mut message = format!("cargo-berth {} failed. {error}", command_verb.as_str());
        let recovery = error
            .downcast_ref::<LedgerError>()
            .and_then(LedgerError::recovery)
            .or_else(|| error.downcast_ref::<GateError>().map(GateError::recovery))
            .unwrap_or_else(|| match command_verb {
                CommandVerb::Init if error.is::<GitError>() => "Restore access to Git. Run `git worktree list`.",
                _ if error.is::<GitError>() => "Run `git status` to inspect the checkout. Verify the objects with `git fsck --full`.",
                CommandVerb::Init if error.is::<JournalCompactionError>() => "Check the original journal with `cargo-berth board --json` before you retry compaction.",
                CommandVerb::Init => "Restore access to the ledger. Run `cargo-berth init`.",
                _ => "Check the repository and ledger with `cargo-berth board --json`.",
            });
        if !recovery.is_empty() {
            if !message.ends_with('.') {
                message.push('.');
            }
            let _ = write!(message, " {recovery}");
        }
        let presentation = match audience {
            LedgerReadFailureAudience::All => hook_facing_presentation(
                command_verb,
                &HookFacingCondition::LedgerUnreadable { message: &message },
            ),
            LedgerReadFailureAudience::DirectCallerOnly => hook_facing_presentation(
                command_verb,
                &HookFacingCondition::OutsideCoordinationDomain,
            ),
        };
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: command_verb,
            status: OutputStatus::LedgerUnreadable,
            exit_code: BerthExit::LedgerUnreadable,
            reservations: Vec::new(),
            blocked_by: Vec::new(),
            message,
            presentation,
            payload: OutputPayload::from_facts(OutputFacts::NoFacts),
        }
    }

    /// Build a typed hard-stop response for a rejected reservation replay.
    pub(crate) fn replay_failure(
        command_verb: CommandVerb,
        path: &Path,
        error: &ReservationReplayError,
    ) -> Self {
        let message = format!(
            "reservation replay failed for {}: {error}. {REVIEW_JOURNAL}",
            path.display()
        );
        let mut output_envelope = Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: command_verb,
            status: OutputStatus::LedgerUnreadable,
            exit_code: BerthExit::LedgerUnreadable,
            reservations: Vec::new(),
            blocked_by: Vec::new(),
            message,
            presentation: EnvelopePresentation::NotProvided,
            payload: OutputPayload::from_facts(OutputFacts::ReplayFailure(
                ReplayFailurePayload::from((path, error)),
            )),
        };
        output_envelope.refresh_post_tool_use_presentation();
        output_envelope
    }

    /// Build a typed hard-stop response for invalid forced-integration permit history.
    pub(crate) fn forced_integration_permit_replay_failure(
        path: &Path,
        error: &ForcedIntegrationPermitReplayError,
    ) -> Self {
        let mut output_envelope = Self {
            output_contract_version:   OUTPUT_CONTRACT_VERSION,
            checkpoint_detail:         CheckpointDetail::None,
            maintenance_notice:        MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb:                      CommandVerb::Integrate,
            status:                    OutputStatus::LedgerUnreadable,
            exit_code:                 BerthExit::LedgerUnreadable,
            reservations:              Vec::new(),
            blocked_by:                Vec::new(),
            message:                   format!(
                "forced-integration permit replay failed for {}: {error}. {REVIEW_JOURNAL}",
                path.display()
            ),
            presentation:              EnvelopePresentation::NotProvided,
            payload:                   OutputPayload::from_facts(OutputFacts::ReplayFailure(
                ReplayFailurePayload::from((path, error)),
            )),
        };
        output_envelope.refresh_post_tool_use_presentation();
        output_envelope
    }

    /// Build a response for a repository that is not participating in coordination.
    pub(crate) fn unconfigured(
        command_verb: CommandVerb,
        expected_configuration_path: &Path,
    ) -> Self {
        let presentation =
            hook_facing_presentation(command_verb, &HookFacingCondition::Unconfigured);

        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: command_verb,
            status: OutputStatus::Unconfigured,
            exit_code: BerthExit::LedgerUnreadable,
            reservations: Vec::new(),
            blocked_by: Vec::new(),
            message: format!(
                "this repository has no cargo-berth configuration at {}; run `cargo-berth init` to create it",
                expected_configuration_path.display()
            ),
            presentation,
            payload: OutputPayload::from_facts(OutputFacts::NoFacts),
        }
    }

    /// Convert a ledger failure into the requesting verb's public response.
    ///
    /// `RepositoryNotFound` is the one failure a harness hook does not state. It means
    /// the directory the tool call ran in is under no git worktree at all, which is not
    /// a ledger this repository owns and failed to read — it is a directory cargo-berth
    /// does not govern. A harness runs `hook post-tool-use` after every Bash call
    /// wherever the session happens to be, so stating it there repeats a repair notice
    /// for a repair nobody can make, once per tool call, forever. This is the same
    /// reasoning that keeps an unconfigured repository silent; see `board_presentation`.
    /// Someone who runs a verb by hand still reads it, in `message`.
    pub(crate) fn ledger_error(command_verb: CommandVerb, error: &LedgerError) -> Self {
        let audience = match error {
            LedgerError::RepositoryNotFound(_) => LedgerReadFailureAudience::DirectCallerOnly,
            _ => LedgerReadFailureAudience::All,
        };
        Self::ledger_unreadable_stated_as(command_verb, error, audience)
    }

    /// Report a named claim while preserving its acquisition and sibling coverage.
    pub(crate) fn selected_claim(
        acquisition: ReservationAcquisition,
        scopes: ReservationScopeSet,
    ) -> Self {
        let id = acquisition.reservation_id;
        let answer_only = matches!(
            acquisition.kind,
            ReservationAcquisitionKind::AlreadyHeld | ReservationAcquisitionKind::Answered
        );
        let message = message_with_session_mapping_publication(
            format!("Recorded claim on reservation {id}."),
            &acquisition.session_mapping_publication,
        );
        let presentation = session_mapping_publication_presentation(
            &message,
            &acquisition.session_mapping_publication,
        );
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Claim,
            status: if answer_only {
                OutputStatus::Answered
            } else {
                OutputStatus::Widened
            },
            exit_code: BerthExit::Clear,
            reservations: vec![id],
            blocked_by: Vec::new(),
            message,
            presentation,
            payload: OutputPayload::from_facts(OutputFacts::Claim(ClaimPayload::Acquired {
                acquisition,
                scopes,
            })),
        }
    }

    /// Refuse a claim whose selected reservation already declares every requested scope.
    pub(crate) fn claim_scopes_already_held(id: ReservationId) -> Self {
        let mut output = Self::invalid_with_recovery(
            CommandVerb::Claim,
            &format!(
                "Reservation {id} already holds every requested scope. No scope was added. Run `cargo-berth board --reservation {id} --json` to check its scopes."
            ),
        );
        output.status = OutputStatus::ScopeAcquisitionRefused;
        output.reservations = vec![id];
        output
    }

    /// Build the successful result for one appended claim.
    pub(crate) fn claimed(
        reservation_id: ReservationId,
        target: TargetView,
        coordination_run_id: CoordinationRunId,
        scopes: ReservationScopeSet,
        marker_publication: CoordinationRunMarkerPublication,
        session_mapping_publication: SessionIdentityMappingPublication,
    ) -> Self {
        let scope_count = scopes.as_slice().len();
        let message = match (&marker_publication, &session_mapping_publication) {
            (
                CoordinationRunMarkerPublication::Published,
                SessionIdentityMappingPublication::Published,
            ) => {
                format!("Claimed {scope_count} reservation scope(s) as {reservation_id}.")
            },
            (
                CoordinationRunMarkerPublication::Unavailable { diagnostic },
                SessionIdentityMappingPublication::Published,
            ) => format!(
                "Claimed {scope_count} reservation scope(s) as {reservation_id}, but the coordination-run marker could not be published: {diagnostic}. Restore coordination run {coordination_run_id} through the process environment before subsequent commands."
            ),
            (
                CoordinationRunMarkerPublication::Published,
                SessionIdentityMappingPublication::LeftUnmapped,
            ) => message_with_session_mapping_publication(
                format!("Claimed {scope_count} reservation scope(s) as {reservation_id}."),
                &session_mapping_publication,
            ),
            (
                CoordinationRunMarkerPublication::Unavailable { diagnostic },
                SessionIdentityMappingPublication::LeftUnmapped,
            ) => message_with_session_mapping_publication(
                format!(
                    "Claimed {scope_count} reservation scope(s) as {reservation_id}, but the coordination-run marker could not be published: {diagnostic}. Restore coordination run {coordination_run_id} through the process environment before subsequent commands."
                ),
                &session_mapping_publication,
            ),
            (
                CoordinationRunMarkerPublication::Published,
                SessionIdentityMappingPublication::ExplicitSelectionAppliesOnlyToCurrentInvocation {
                    ..
                },
            ) => format!(
                "Claimed {scope_count} reservation scope(s) as {reservation_id}. The explicit reservation selection applies only to this invocation because no usable harness session id was supplied."
            ),
            (
                CoordinationRunMarkerPublication::Unavailable { diagnostic },
                SessionIdentityMappingPublication::ExplicitSelectionAppliesOnlyToCurrentInvocation {
                    ..
                },
            ) => format!(
                "Claimed {scope_count} reservation scope(s) as {reservation_id}, but the coordination-run marker could not be published: {diagnostic}. The explicit reservation selection applies only to this invocation because no usable harness session id was supplied. Restore coordination run {coordination_run_id} through the process environment before subsequent commands."
            ),
            (
                CoordinationRunMarkerPublication::Published,
                SessionIdentityMappingPublication::Unavailable { diagnostic },
            ) => format!(
                "Claimed {scope_count} reservation scope(s) as {reservation_id}, but the harness session mapping could not be published: {diagnostic}. Later session-keyed drift checks may require an explicit coordination run and reservation."
            ),
            (
                CoordinationRunMarkerPublication::Unavailable {
                    diagnostic: marker_diagnostic,
                },
                SessionIdentityMappingPublication::Unavailable {
                    diagnostic: session_diagnostic,
                },
            ) => format!(
                "Claimed {scope_count} reservation scope(s) as {reservation_id}, but neither fallback identity publication completed. Coordination-run marker: {marker_diagnostic}. Harness session mapping: {session_diagnostic}. Restore coordination run {coordination_run_id} through the process environment and name reservation {reservation_id} explicitly for later drift checks."
            ),
        };
        let presentation =
            claimed_presentation(reservation_id, &message, &session_mapping_publication);
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Claim,
            status: OutputStatus::Claimed,
            exit_code: BerthExit::Clear,
            reservations: vec![reservation_id],
            blocked_by: Vec::new(),
            message,
            presentation,
            payload: OutputPayload::from_facts(OutputFacts::Claim(ClaimPayload::Claimed {
                reservation_id,
                target,
                coordination_run_id,
                scopes,
                marker_publication,
                session_mapping_publication,
            })),
        }
    }

    /// Build the successful result for a claim that recorded answers only.
    pub(crate) fn answered(
        reservation_id: Option<ReservationId>,
        blockers: WireOrderedReservationIds,
        recorded_orderings: &RecordedOrderings,
        scopes: ReservationScopeSet,
        answer_policy: ClaimAnswerPolicy,
    ) -> Self {
        let scope_count = scopes.as_slice().len();
        let blocker_list = blockers
            .as_slice()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let (mut message, summary) = match answer_policy {
            ClaimAnswerPolicy::CallerRequest(()) => {
                let message = reservation_id.map_or_else(
                    || format!(
                        "Deferred the integration order with {blocker_list} on {scope_count} reservation scope(s). The answer means this worktree may edit those paths. It acquired no reservation and holds no work at integration."
                    ),
                    |reservation_id| format!(
                        "Deferred the integration order with {blocker_list} on {scope_count} reservation scope(s). The answer means this worktree may edit those paths. It acquired no reservation. Reservation {reservation_id} waits at integration until you set its order with each holder."
                    ),
                );
                (message, "cargo-berth recorded a deferred overlap answer.")
            },
            ClaimAnswerPolicy::RepositoryDefault(default_answer) => {
                let message = format!(
                    "{} The answer covers {blocker_list} on {scope_count} reservation scope(s). It acquired no reservation, and this worktree may edit those paths. The answer sets no hold at integration. The first ready checkpoint merges first. Each other worktree merges that checkpoint into its work.",
                    default_answer_preface(default_answer)
                );
                (
                    message,
                    "cargo-berth recorded the repository's default overlap answer.",
                )
            },
        };
        message.push_str(&acquiring_claim_instruction(&blockers, recorded_orderings));
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Claim,
            status: OutputStatus::Answered,
            exit_code: BerthExit::Clear,
            reservations: reservation_id.into_iter().collect(),
            blocked_by: Vec::new(),
            presentation: presentation::engine_message_block(summary, &message).into(),
            message,
            payload: OutputPayload::from_facts(OutputFacts::Claim(ClaimPayload::Answered {
                reservation_id,
                blockers,
                scopes,
            })),
        }
    }

    /// Build a complete drift result with status and process outcome in agreement.
    pub(crate) fn drift(outcome: DriftOutcome) -> Self {
        let report = match outcome {
            DriftOutcome::Checked(report) => report,
            DriftOutcome::NotChecked { not_checked } => {
                return Self::drift_not_checked(not_checked);
            },
        };
        let has_incursion = report.results.iter().any(|result| {
            result.has_effect(|effect| matches!(effect, DriftEffect::Incursion { .. }))
        });
        let has_collision = report.results.iter().any(|result| {
            result.has_effect(|effect| matches!(effect, DriftEffect::Collision { .. }))
        });
        let has_widen = report.results.iter().any(|result| {
            result.has_effect(|effect| matches!(effect, DriftEffect::Widened { .. }))
        });
        let has_unknown_phase_start = report.results.iter().any(|result| {
            matches!(
                result,
                ReservationDriftResult::PhaseStartObjectUnknown { .. }
            )
        });
        let status = if has_incursion
            || matches!(
                &report.path_attribution,
                DriftPathAttributionOutcome::IncursionDetected { .. }
            ) {
            OutputStatus::Incursion
        } else if has_collision {
            OutputStatus::DriftCollision
        } else if has_widen
            || matches!(
                &report.path_attribution,
                DriftPathAttributionOutcome::FirstTouchReserved { .. }
            )
        {
            OutputStatus::Widened
        } else if matches!(
            report.scope_acquisition,
            DriftScopeAcquisition::RefusedToSecondRun { .. }
        ) {
            // `OutputStatus::ScopeAcquisitionRefused` outranks attribution and unreadable
            // phase-start conditions because each names a remedy refused by
            // `DriftScopeAcquisition::RefusedToSecondRun`: `drift --reservation <id>`
            // for attribution, `drift --full` for an unreadable phase start.
            // Ranking either first tells a refused caller to run a command that cannot succeed,
            // so refusal is the answer whenever no `DriftEffect` outranks it.
            OutputStatus::ScopeAcquisitionRefused
        } else if matches!(
            &report.path_attribution,
            DriftPathAttributionOutcome::Ambiguous { .. }
        ) {
            OutputStatus::DriftAttributionRequired
        } else if has_unknown_phase_start {
            OutputStatus::ObjectUnknown
        } else if report.file_judgment.withheld() {
            OutputStatus::HolderUnread
        } else {
            OutputStatus::Clear
        };
        let exit_code = if report.has_blocking_effect() {
            BerthExit::BlockedByOverlap
        } else if matches!(
            report.scope_acquisition,
            DriftScopeAcquisition::RefusedToSecondRun { .. }
        ) {
            BerthExit::UsageError
        } else if status == OutputStatus::HolderUnread {
            BerthExit::BlockedByContention
        } else {
            BerthExit::Clear
        };
        let reservations = report.reservation_ids();
        let blocked_by = report.blocking_reservation_ids().into_vec();
        let message = drift_message(&report);
        let mut output_envelope = Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Drift,
            status,
            exit_code,
            reservations,
            blocked_by,
            message,
            presentation: EnvelopePresentation::NotProvided,
            payload: OutputPayload::from_facts(OutputFacts::Drift(DriftOutcome::Checked(report))),
        };
        output_envelope.refresh_post_tool_use_presentation();
        output_envelope
    }

    /// A deferred comparison is visible to the command caller and silent to `PostToolUse`.
    fn drift_not_checked(reason: DriftNotCheckedReason) -> Self {
        let (status, message) = match reason {
            DriftNotCheckedReason::GitOperationInProgress => (
                OutputStatus::GitOperationInProgress,
                "A git operation in progress holds this worktree's index.lock; drift not checked. If no git operation is running, inspect the lock left by the interrupted operation before retrying.",
            ),
        };
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Drift,
            status,
            exit_code: BerthExit::Clear,
            reservations: Vec::new(),
            blocked_by: Vec::new(),
            message: message.to_owned(),
            presentation: EnvelopePresentation::NotProvided,
            payload: OutputPayload::from_facts(OutputFacts::Drift(DriftOutcome::NotChecked {
                not_checked: reason,
            })),
        }
    }

    /// Build a typed rejection when no additional live reservation is permitted.
    pub(crate) fn reservation_limit_reached(maximum: u32, directory: &Path) -> Self {
        let message = format!(
            "Cannot claim at {}. The repository has reached its limit of {maximum} live reservations. {REVIEW_ORDER}",
            directory.display()
        );
        let presentation = engine_result_presentation(&message, &message);
        Self::limit_response(
            CommandVerb::Claim,
            message,
            presentation,
            OutputFacts::Claim(ClaimPayload::ReservationLimitReached { maximum }),
        )
    }

    /// Report the same reservation limit under the check command's typed payload.
    pub(crate) fn check_reservation_limit_reached(maximum: u32, journal: &Path) -> Self {
        let message = format!(
            "Cannot reserve paths during check. The journal at {} has reached the limit of {maximum} live reservations. {REVIEW_ORDER}",
            journal.display()
        );
        let presentation = engine_result_presentation(CHECK_REJECTED_REQUEST_SUMMARY, &message);
        Self::limit_response(
            CommandVerb::Check,
            message,
            presentation,
            OutputFacts::Check(CheckPayload::ReservationLimitReached { maximum }),
        )
    }

    const fn limit_response(
        verb: CommandVerb,
        message: String,
        presentation: EnvelopePresentation,
        facts: OutputFacts,
    ) -> Self {
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb,
            status: OutputStatus::ReservationLimitReached,
            exit_code: BerthExit::BlockedByOverlap,
            reservations: Vec::new(),
            blocked_by: Vec::new(),
            message,
            presentation,
            payload: OutputPayload::from_facts(facts),
        }
    }

    /// Build a claim rejection naming each live edge the sequence answer contradicts.
    pub(crate) fn claim_contradicts_live_ordering(
        contradicted: Vec<ContradictedOrdering>,
        command: &str,
    ) -> Self {
        let mut blocked_by = Vec::<ReservationId>::new();
        for contradicted_ordering in &contradicted {
            if !blocked_by.contains(&contradicted_ordering.reservation_id) {
                blocked_by.push(contradicted_ordering.reservation_id);
            }
        }
        let edges = contradicted
            .iter()
            .map(|contradicted_ordering| {
                format!(
                    "edge {} between holder {} and reservation {}",
                    contradicted_ordering.edge_id,
                    contradicted_ordering.holder,
                    contradicted_ordering.reservation_id
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        let message = format!(
            "This answer orders the opposite way to a live ordering edge this run already recorded in this worktree: {edges}. To replace the earlier order, run `{command}`."
        );
        let presentation = engine_result_presentation(&message, &message);
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Claim,
            status: OutputStatus::ContradictsLiveOrdering,
            exit_code: BerthExit::BlockedByOverlap,
            reservations: Vec::new(),
            blocked_by,
            message,
            presentation,
            payload: OutputPayload::from_facts(OutputFacts::Claim(
                ClaimPayload::ContradictsLiveOrdering { contradicted },
            )),
        }
    }

    /// Build a typed claim rejection when no additional ordering edge is permitted.
    pub(crate) fn claim_ordering_edge_limit_reached(maximum: u32, directory: &Path) -> Self {
        let message = format!(
            "Cannot record the claim answer at {}. Its edges would exceed the limit of {maximum} ordering edges. {REVIEW_ORDER}",
            directory.display()
        );
        let presentation = engine_result_presentation(&message, &message);
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Claim,
            status: OutputStatus::OrderingEdgeLimitReached,
            exit_code: BerthExit::BlockedByOrdering,
            reservations: Vec::new(),
            blocked_by: Vec::new(),
            message,
            presentation,
            payload: OutputPayload::from_facts(OutputFacts::Claim(
                ClaimPayload::OrderingEdgeLimitReached { maximum },
            )),
        }
    }

    /// Build the successful response for a recorded ordering edge.
    pub(crate) fn sequenced(edge: OrderingEdge, readiness: EdgeReadiness) -> Self {
        let edge_id = edge.edge_id;
        let before = edge.before;
        let after = edge.after;
        let message = format!("Recorded ordering edge {edge_id}: {before} before {after}.");
        let summary = format!("cargo-berth recorded ordering edge {edge_id}.");
        let presentation = engine_result_presentation(&summary, &message);
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Sequence,
            status: OutputStatus::Sequenced,
            exit_code: BerthExit::Clear,
            reservations: vec![before, after],
            blocked_by: if readiness.holds_successor() {
                vec![before]
            } else {
                Vec::new()
            },
            message,
            presentation,
            payload: OutputPayload::from_facts(OutputFacts::Sequence(SequencePayload::Sequenced {
                edge,
                readiness,
            })),
        }
    }

    /// Refuse a proposed ordering before the journal changes.
    fn ordering_refusal(verb: CommandVerb, message: String) -> Self {
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb,
            status: OutputStatus::OrderingCycle,
            exit_code: BerthExit::BlockedByOrdering,
            reservations: Vec::new(),
            blocked_by: Vec::new(),
            presentation: ordering_refusal_presentation(&message),
            message,
            payload: OutputPayload::from_facts(OutputFacts::NoFacts),
        }
    }

    /// Refuse all the proposed claim edges together.
    pub(crate) fn ordering_cycle_refused(verb: CommandVerb, cycle: &OrderingCycle) -> Self {
        Self::ordering_refusal(verb, ordering_cycle_message(cycle))
    }

    /// Keep the sequence payload and describe the closed traversal.
    pub(crate) fn describe_ordering_cycle(&mut self, cycle: &OrderingCycle) {
        self.message = ordering_cycle_message(cycle);
        self.presentation = ordering_refusal_presentation(&self.message);
    }

    /// Build a locked semantic rejection for a requested ordering edge.
    pub(crate) fn sequence_rejected(
        first: ReservationId,
        then: ReservationId,
        reason: SequenceRejectionKind,
    ) -> Self {
        let (status, exit_code, message) = reason.response(first, then);
        let blocked_by = reason.blocked_by(first, then);
        let presentation = engine_result_presentation(
            "cargo-berth did not record the requested ordering edge.",
            &message,
        );
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Sequence,
            status,
            exit_code,
            reservations: vec![first, then],
            blocked_by,
            message,
            presentation,
            payload: OutputPayload::from_facts(OutputFacts::Sequence(SequencePayload::Rejected {
                first,
                then,
                reason,
            })),
        }
    }

    /// Build an integration rejection that retains the inactive identity source.
    pub(crate) fn integration_rejected(
        reservation_id: ReservationId,
        reason: CoordinationIdentityRejection,
    ) -> Self {
        if let Some(not_read) = reason.earlier_claims_not_read() {
            return Self::earlier_claims_not_read(CommandVerb::Integrate, not_read);
        }
        let message = reason.to_string();
        let summary = format!("cargo-berth rejected integration for reservation {reservation_id}.");
        let presentation = engine_result_presentation(&summary, &message);
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Integrate,
            status: OutputStatus::InvalidInput,
            exit_code: BerthExit::UsageError,
            reservations: vec![reservation_id],
            blocked_by: Vec::new(),
            message,
            presentation,
            payload: OutputPayload::from_facts(OutputFacts::Integrate(
                IntegrationPayload::Rejected { reason },
            )),
        }
    }

    /// Build a shared coordination-identity rejection for a validating command.
    pub(crate) fn coordination_identity_rejected(
        command_verb: CommandVerb,
        reason: CoordinationIdentityRejection,
    ) -> Self {
        if let Some(not_read) = reason.earlier_claims_not_read() {
            return Self::earlier_claims_not_read(command_verb, not_read);
        }
        let reservations = reason.reservation_ids();
        let message = reason.to_string();
        let mut output_envelope = Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: command_verb,
            status: OutputStatus::InvalidInput,
            exit_code: BerthExit::UsageError,
            reservations,
            blocked_by: Vec::new(),
            message,
            presentation: EnvelopePresentation::NotProvided,
            payload: OutputPayload::from_facts(OutputFacts::CoordinationIdentity(reason)),
        };
        output_envelope.refresh_post_tool_use_presentation();
        output_envelope
    }

    /// Build the result of removing only the current harness-session mapping.
    pub(crate) fn current_session_mapping_removed(removal: CurrentSessionMappingRemoval) -> Self {
        let (status, exit_code, message) = match removal {
            CurrentSessionMappingRemoval::Removed => (
                OutputStatus::SessionMappingCleared,
                BerthExit::Clear,
                "Removed the current harness-session mapping. No reservation or edit decision changed.",
            ),
            CurrentSessionMappingRemoval::AlreadyAbsent => (
                OutputStatus::SessionMappingCleared,
                BerthExit::Clear,
                "The current harness session had no stored mapping. No reservation or edit decision changed.",
            ),
            CurrentSessionMappingRemoval::CurrentSessionUnavailable => (
                OutputStatus::SessionMappingUnavailable,
                BerthExit::UsageError,
                "This command had no usable harness session. In the session that selected the finished or abandoned work, run `cargo-berth identity clear-session --json`. No session mapping changed.",
            ),
        };
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Identity,
            status,
            exit_code,
            reservations: Vec::new(),
            blocked_by: Vec::new(),
            message: message.to_owned(),
            presentation: EnvelopePresentation::NotProvided,
            payload: OutputPayload::from_facts(OutputFacts::Identity(removal.into())),
        }
    }

    /// Build a claim rejection that names every foreign holder and who chooses the answer.
    pub(crate) fn blocked_claim(
        conflicts: Vec<ReservationConflict>,
        approver: Option<OverlapApprover>,
    ) -> Self {
        let blocked_by = conflicts
            .iter()
            .map(|conflict| conflict.reservation_id)
            .collect();
        let message =
            with_waiting_proofs(blocked_message(&conflicts, approver.as_ref()), &conflicts);
        let refusal_detail = blocked_claim_refusal_detail(&conflicts, approver.as_ref());
        let presentation = presentation::blocked_refusal_block("claim", &refusal_detail).into();
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Claim,
            status: OutputStatus::BlockedByOverlap,
            exit_code: BerthExit::BlockedByOverlap,
            reservations: Vec::new(),
            blocked_by,
            message,
            presentation,
            payload: OutputPayload::from_facts(OutputFacts::Claim(ClaimPayload::Blocked {
                conflicts,
                approver,
            })),
        }
    }

    /// Keep the blocked claim contract while leading its detail with an actionable answer repair.
    pub(crate) fn blocked_claim_with_answer_recovery(
        conflicts: Vec<ReservationConflict>,
        approver: Option<OverlapApprover>,
        message: String,
    ) -> Self {
        let message = with_waiting_proofs(message, &conflicts);
        let detail = format!(
            "{message}\n\n{}\n\n{}",
            claim_holder_facts(&conflicts),
            overlap_answer_chooser(approver.as_ref()),
        );
        let mut envelope = Self::blocked_claim(conflicts, approver);
        envelope.message = message;
        envelope.presentation = presentation::blocked_refusal_block("claim", &detail).into();
        envelope
    }

    /// Build a successful edit check whose locked transaction established protection, after the
    /// repository's default answer authorized the edit against `answered` when it names any
    /// holder.
    pub(crate) fn clear_check(
        scopes: ReservationScopeSet,
        acquisition: ReservationAcquisition,
        answered: Option<WireOrderedReservationIds>,
    ) -> Self {
        let message = match acquisition.kind {
            ReservationAcquisitionKind::Appended => {
                "No foreign reservation overlaps the requested paths; a first-touch reservation was acquired."
            },
            ReservationAcquisitionKind::Widened => {
                "No foreign reservation overlaps the requested paths; the acting run's first-touch reservation was widened."
            },
            ReservationAcquisitionKind::Answered => {
                "The overlap answer was recorded without acquiring paths."
            },
            ReservationAcquisitionKind::AlreadyHeld => {
                "No foreign reservation overlaps the requested paths; the acting run already holds them."
            },
        };
        Self::successful_check(scopes, acquisition, answered, message)
    }

    pub(crate) fn accepted_files(
        scopes: ReservationScopeSet,
        acquisition: ReservationAcquisition,
    ) -> Self {
        Self::successful_check(
            scopes,
            acquisition,
            None,
            "The selected reservation already declares these files. cargo-berth skipped the conflict check.",
        )
    }

    fn successful_check(
        scopes: ReservationScopeSet,
        acquisition: ReservationAcquisition,
        answered: Option<WireOrderedReservationIds>,
        message: &str,
    ) -> Self {
        let message = message_with_session_mapping_publication(
            message.to_owned(),
            &acquisition.session_mapping_publication,
        );
        let message = acquisition
            .already_held
            .iter()
            .fold(message, |message, held| {
                let paths = held
                    .scopes
                    .as_slice()
                    .iter()
                    .map(|scope| scope.path.to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "{message} Requested paths {paths} are already held by sibling reservation {}.",
                    held.reservation_id
                )
            });
        let (message, presentation) = if let Some(answered) = &answered {
            let answered_list = answered
                .as_slice()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let message = format!(
                "The repository's default overlap answer authorized this edit against {answered_list} with no integration order: nothing is held at integration, and whichever checkpoint is ready first merges first. {message}"
            );
            let presentation = presentation::engine_message_block(
                "cargo-berth recorded the repository's default overlap answer.",
                &message,
            )
            .into();
            (message, presentation)
        } else {
            let presentation = session_mapping_publication_presentation(
                &message,
                &acquisition.session_mapping_publication,
            );
            (message, presentation)
        };
        let reservation_id = acquisition.reservation_id;
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Check,
            status: OutputStatus::Clear,
            exit_code: BerthExit::Clear,
            reservations: vec![reservation_id],
            blocked_by: Vec::new(),
            message,
            presentation,
            payload: OutputPayload::from_facts(OutputFacts::Check(CheckPayload::Clear {
                scopes,
                acquisition,
                answered,
            })),
        }
    }

    /// Build a mutation-free rejection when no mapping selects one active reservation.
    pub(crate) fn ambiguous_active_run_reservations(
        command_verb: CommandVerb,
        candidates: &[PhaseReservationCandidate],
        repository_root: &Path,
    ) -> Self {
        let candidate_reservation_ids = WireOrderedReservationIds::sorted(
            candidates
                .iter()
                .map(|candidate| candidate.reservation_id)
                .collect(),
        );
        let rendered_candidates = candidates
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let work_start = coordination_identity::work_start_command(Some(repository_root));
        let message = format!(
            "No session names one phase's reservation among {rendered_candidates}. Start work with `{work_start}`. To select a candidate for this edit, run `{AMBIGUOUS_RESERVATION_RECOVERY_COMMAND}`. No reservation was appended or widened, and no session was mapped to one."
        );
        let presentation = presentation::ambiguous_first_touch_block(&message, candidates).into();
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: command_verb,
            status: OutputStatus::AmbiguousActiveRunReservations,
            exit_code: BerthExit::BlockedByOverlap,
            reservations: candidate_reservation_ids.as_slice().to_vec(),
            blocked_by: Vec::new(),
            message,
            presentation,
            payload: OutputPayload::from_facts(OutputFacts::FirstTouchReservationSelection(
                FirstTouchReservationSelectionPayload::AmbiguousActiveRunReservations {
                    candidate_reservation_ids,
                },
            )),
        }
    }

    /// Print the exact path and reservation in each recovery command.
    pub(crate) fn edit_hook_ambiguity_recovery(&self, path: &str) -> String {
        if self.status != OutputStatus::AmbiguousActiveRunReservations {
            return String::new();
        }
        let path = coordination_identity::shell_quote(&format!("file:{path}"));
        let commands = self
            .reservations
            .iter()
            .map(|reservation| {
                let command =
                    format!("cargo-berth check --reservation {reservation} --path {path}");
                format!("- `{command}`")
            })
            .collect::<Vec<_>>()
            .join("\n");
        format!("Run one of these commands for this edit.\n\n{commands}")
    }

    /// Build a blocked mutation-free edit check that names who chooses the answer.
    pub(crate) fn blocked_check(
        scopes: ReservationScopeSet,
        conflicts: Vec<ReservationConflict>,
        approver: Option<OverlapApprover>,
    ) -> Self {
        let blocked_by = conflicts
            .iter()
            .map(|conflict| conflict.reservation_id)
            .collect();
        let message = blocked_message(&conflicts, approver.as_ref());
        let refusal_detail = blocked_edit_refusal_detail(&scopes, &conflicts, approver.as_ref());
        let presentation = presentation::blocked_refusal_block("check", &refusal_detail).into();
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Check,
            status: OutputStatus::BlockedByOverlap,
            exit_code: BerthExit::BlockedByOverlap,
            reservations: Vec::new(),
            blocked_by,
            message,
            presentation,
            payload: OutputPayload::from_facts(OutputFacts::Check(CheckPayload::Blocked {
                scopes,
                conflicts,
                approver,
            })),
        }
    }

    /// Build a caller-correctable request rejection.
    pub(crate) fn invalid_input(command_verb: CommandVerb, diagnostic: &str) -> Self {
        let diagnostic = diagnostic.trim_end_matches('.');
        let message = match command_verb {
            CommandVerb::Board
            | CommandVerb::Drift
            | CommandVerb::Renew
            | CommandVerb::Retarget => format!("{diagnostic}. {LIST_RESERVATIONS}"),
            CommandVerb::Init => format!(
                "{diagnostic}. Correct the configured trunk in berth.toml. Run `cargo-berth init`."
            ),
            _ => format!(
                "{diagnostic}. Run `cargo-berth {} --help` to check the arguments.",
                command_verb.as_str()
            ),
        };
        Self::invalid_with_recovery(command_verb, &message)
    }

    pub(crate) fn invalid_with_recovery(command_verb: CommandVerb, diagnostic: &str) -> Self {
        Self {
            output_contract_version:   OUTPUT_CONTRACT_VERSION,
            checkpoint_detail:         CheckpointDetail::None,
            maintenance_notice:        MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb:                      command_verb,
            status:                    OutputStatus::InvalidInput,
            exit_code:                 BerthExit::UsageError,
            reservations:              Vec::new(),
            blocked_by:                Vec::new(),
            message:                   diagnostic.to_owned(),
            presentation:              hook_facing_presentation(
                command_verb,
                &HookFacingCondition::InvalidInput { diagnostic },
            ),
            payload:                   OutputPayload::from_facts(OutputFacts::NoFacts),
        }
    }

    /// Include the ownership findings in a release refusal.
    pub(crate) fn with_checkpoint_ownership(
        mut self,
        findings: Vec<CheckpointOwnershipFinding>,
        advice: ProtectedPathAdvice,
        instructions: &str,
    ) -> Self {
        for finding in &findings {
            if let CheckpointOwnershipFinding::Path(path) = finding
                && !matches!(advice, ProtectedPathAdvice::Stated)
                && !matches!(path.check, CheckpointOwnershipCheck::LaterClaimSuffix)
                && (!matches!(advice, ProtectedPathAdvice::Numbered)
                    || !matches!(
                        path.check,
                        CheckpointOwnershipCheck::ProtectedByOtherWork { .. }
                    ))
            {
                let action = match (advice, &path.check) {
                    (
                        ProtectedPathAdvice::OpenOwner,
                        CheckpointOwnershipCheck::ProtectedByOtherWork { .. },
                    ) => "with",
                    _ => "before you run",
                };
                let _ = write!(
                    self.message,
                    " For {:?}, review ownership {action} `{}`.",
                    path.path.as_str(),
                    path.command
                );
            }
        }
        self.message.push_str(instructions);
        self.payload.checkpoint_ownership = findings;
        self
    }

    /// Convert a drift envelope into the commit hook's silent-or-warning behavior.
    pub(crate) fn post_commit_rendering(&self) -> PostCommitRendering {
        let message = self.published_message();
        if matches!(self.status, OutputStatus::Clear)
            && (self.has_deferred_maintenance()
                || matches!(&self.payload.facts,
                OutputFacts::Drift(DriftOutcome::Checked(report)) if report.file_judgment.needs_recheck()))
        {
            return PostCommitRendering::Warning(message);
        }
        match self.status {
            OutputStatus::Clear | OutputStatus::Unconfigured => PostCommitRendering::Silent,
            // The fallback `PostCommitRendering::Warning` below describes an aborted run: it offers
            // `drift --full`, which `OutputStatus::ScopeAcquisitionRefused` would refuse the same
            // way, and calls the check incomplete two clauses before `message` says the check
            // observed and recorded everything it found.
            OutputStatus::ScopeAcquisitionRefused => PostCommitRendering::Warning(format!(
                "cargo-berth completed the post-commit drift check and refused this run's scope acquisition. {message} This commit remains in place."
            )),
            OutputStatus::Widened
            | OutputStatus::Incursion
            | OutputStatus::DriftCollision
            | OutputStatus::GitOperationInProgress => PostCommitRendering::Warning(message),
            OutputStatus::LedgerUnreadable => PostCommitRendering::Warning(format!(
                "cargo-berth could not check this commit's drift because the ledger was unreadable. {message} Run `cargo-berth drift --full` by hand; this commit remains in place."
            )),
            OutputStatus::Contention => PostCommitRendering::Warning(format!(
                "cargo-berth could not check this commit's drift. {message} Run `cargo-berth drift --full` by hand; this commit remains in place."
            )),
            OutputStatus::Unimplemented
            | OutputStatus::BoardReady
            | OutputStatus::Initialized
            | OutputStatus::ProjectionRepaired
            | OutputStatus::JournalCompacted
            | OutputStatus::Reinitialized
            | OutputStatus::TerminalViewFailed
            | OutputStatus::Claimed
            | OutputStatus::Answered
            | OutputStatus::DriftAttributionRequired
            | OutputStatus::AmbiguousActiveRunReservations
            | OutputStatus::ReservationLimitReached
            | OutputStatus::OrderingEdgeLimitReached
            | OutputStatus::BlockedByOverlap
            | OutputStatus::ContradictsLiveOrdering
            | OutputStatus::BlockedByOrdering
            | OutputStatus::InvalidInput
            | OutputStatus::HolderUnread
            | OutputStatus::Sequenced
            | OutputStatus::DuplicateOrderingEdge
            | OutputStatus::OrderingCycle
            | OutputStatus::Outstanding
            | OutputStatus::Integrated
            | OutputStatus::TrunkRewritten
            | OutputStatus::ObjectUnknown
            | OutputStatus::Released
            | OutputStatus::Recovered
            | OutputStatus::Renewed
            | OutputStatus::Retargeted
            | OutputStatus::SessionMappingCleared
            | OutputStatus::SessionMappingUnavailable
            | OutputStatus::IncursionResolved => PostCommitRendering::Warning(format!(
                "cargo-berth could not complete the post-commit drift check. {message} Run `cargo-berth drift --full` by hand; this commit remains in place."
            )),
        }
    }

    /// Build a bounded lock-contention result with retry guidance.
    pub(crate) fn contention(command_verb: CommandVerb, diagnostic: &str) -> Self {
        Self {
            output_contract_version:   OUTPUT_CONTRACT_VERSION,
            checkpoint_detail:         CheckpointDetail::None,
            maintenance_notice:        MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb:                      command_verb,
            status:                    OutputStatus::Contention,
            exit_code:                 BerthExit::BlockedByContention,
            reservations:              Vec::new(),
            blocked_by:                Vec::new(),
            message:                   diagnostic.to_owned(),
            presentation:              hook_facing_presentation(
                command_verb,
                &HookFacingCondition::Contention { diagnostic },
            ),
            payload:                   OutputPayload::from_facts(OutputFacts::NoFacts),
        }
    }

    /// Refuse a request because a worktree with a reservation could not be read safely.
    pub(crate) fn holder_unread(command_verb: CommandVerb, refusal: UnreadHolderRefusal) -> Self {
        Self {
            output_contract_version:   OUTPUT_CONTRACT_VERSION,
            checkpoint_detail:         CheckpointDetail::None,
            maintenance_notice:        MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb:                      command_verb,
            status:                    OutputStatus::HolderUnread,
            exit_code:                 BerthExit::BlockedByContention,
            reservations:              Vec::new(),
            blocked_by:                refusal.reservations,
            presentation:              engine_result_presentation(
                HOLDER_UNREAD_SUMMARY,
                &refusal.message,
            ),
            message:                   refusal.message,
            payload:                   OutputPayload::from_facts(OutputFacts::NoFacts),
        }
    }

    /// Report that the session index does not hold the claims from before an update yet.
    ///
    /// The hook of a Bash call states nothing, because the next call checks the files again.
    pub(crate) fn earlier_claims_not_read(
        command_verb: CommandVerb,
        not_read: &EarlierClaimsNotRead,
    ) -> Self {
        let output = Self::contention(command_verb, EARLIER_CLAIMS_NOT_READ_SUMMARY);
        if matches!(
            EngineAnswerOccasion::current(),
            EngineAnswerOccasion::CompletedBashCall
        ) {
            return output;
        }
        let detail = format!("{not_read}{EARLIER_CLAIMS_NOT_READ_DETAIL}");
        Self {
            message: format!("{EARLIER_CLAIMS_NOT_READ_SUMMARY} {detail}"),
            presentation: engine_result_presentation(EARLIER_CLAIMS_NOT_READ_SUMMARY, &detail),
            ..output
        }
    }

    /// Report later commits of a removed holder that the target does not have.
    pub(crate) fn release_with_later_work(
        reservation_id: ReservationId,
        pending_paths: Vec<ReservationScopePath>,
        marker: CoordinationRunMarkerRetirement,
        source: &LaterWorkSource,
        protected_tip: &ProtectedReservationTip,
        target: &IntegrationTarget,
    ) -> Self {
        let message = format!(
            "Reservation {reservation_id} remains outstanding; {} has the work of the saved commit {protected_tip}, but not the later work of {source}. Pending paths: {}. Integrate {source}. Run `cargo-berth release {reservation_id}`.",
            target.reference(),
            joined_paths(&pending_paths)
        );
        Self::release_in_state(
            ReleasePayload::Outstanding {
                reservation_id,
                pending_paths,
                marker,
            },
            FinishedRelease::Open,
            message,
        )
    }

    /// Name the files that the last read of a removed worktree found without a commit.
    pub(crate) fn with_uncommitted_paths_of_removed_worktree(
        self,
        worktree_root: &CanonicalWorktreeRoot,
        uncommitted_paths: &[ReservationScopePath],
    ) -> Self {
        let notice = format!(
            "At the last read, the removed worktree {worktree_root} had uncommitted changes in: {}.",
            joined_paths(uncommitted_paths)
        );
        self.with_notices(
            "cargo-berth found uncommitted changes in a worktree before its removal.",
            vec![notice],
        )
    }

    /// Name the files that a checkpoint accepted and the reservation does not hold, and the other
    /// open reservations that hold them. Without such a file, the response stays the same.
    pub(crate) fn with_unreserved_checkpoint_files(
        self,
        reservation_id: ReservationId,
        files: &[UnreservedCheckpointFile],
    ) -> Self {
        if files.is_empty() {
            return self;
        }
        let files = files
            .iter()
            .map(|file| {
                let holders = file
                    .holders
                    .iter()
                    .map(|holder| {
                        format!(
                            "reservation {} in worktree {}",
                            holder.reservation_id, holder.worktree_root
                        )
                    })
                    .collect::<Vec<_>>();
                if holders.is_empty() {
                    file.path.to_string()
                } else {
                    format!("{} (held by {})", file.path, holders.join(" and "))
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        self.with_checkpoint_detail(CheckpointDetail::AcceptedFiles(format!(
            "The checkpoint contains files that reservation {reservation_id} does not hold: {files}."
        )))
    }

    /// Keep this detail for the answer after both passes.
    pub(crate) fn with_checkpoint_detail(mut self, detail: CheckpointDetail) -> Self {
        self.checkpoint_detail = detail;
        self
    }

    /// Name the files that the target can lack. Give commands only when no notice gives the step.
    /// If there are no such files, the message stays the same.
    ///
    /// The `pending_paths` of `not_integrated` evidence come from the same `files`, so the message
    /// and the payload agree.
    pub(crate) fn with_unlanded_accepted_files(
        mut self,
        reservation_id: ReservationId,
        files: &UnlandedAcceptedFiles,
        next_step: ReleaseNextStep,
    ) -> Self {
        if let OutputFacts::Release(ReleasePayload::EvidenceRevalidated {
            evidence: IntegrationEvidenceStatus::NotIntegrated,
            pending_paths,
            ..
        }) = &mut self.payload.facts
        {
            *pending_paths = files.pending_paths();
        }
        let (missing, unproved) = match files {
            UnlandedAcceptedFiles::Compared { missing, unproved } => {
                (missing.as_slice(), unproved.as_slice())
            },
            UnlandedAcceptedFiles::NotCompared(scopes) => ([].as_slice(), scopes.as_slice()),
        };
        let mut sentences = Vec::new();
        if !missing.is_empty() {
            sentences.push(format!(
                "The integration target does not have these files of reservation {reservation_id}: {}.",
                joined_paths(missing)
            ));
            if matches!(next_step, ReleaseNextStep::Outcome) {
                sentences.push(release_after_landing(reservation_id));
            }
        }
        if !unproved.is_empty() {
            let introduction = match next_step {
                ReleaseNextStep::Outcome => "Check these files",
                ReleaseNextStep::Notice => "Unproved files",
            };
            sentences.push(format!(
                "{introduction} of reservation {reservation_id}: {}. cargo-berth cannot prove that the integration target has their released work, because the content is different or Git cannot compare it.",
                joined_paths(unproved)
            ));
        }
        if sentences.is_empty() {
            return self;
        }
        if matches!(next_step, ReleaseNextStep::Outcome) && !self.names_unproved_work_exits() {
            sentences.push(unproved_work_exits(reservation_id));
        }
        self.with_notices(
            "The integration target can lack files of the reservation.",
            vec![sentences.join(" ")],
        )
    }

    /// Name the first part of the reservation without proof.
    pub(crate) fn with_unproven_part(self, id: ReservationId, part: &UnprovenPhasePart) -> Self {
        let (summary, notice) = match part {
            UnprovenPhasePart::Commits { start, last } => (
                "The integration target lacks proof for a part of the reservation.",
                format!(
                    "cargo-berth cannot prove that the integration target has the work of commits {start}..{last} of reservation {id}."
                ),
            ),
            UnprovenPhasePart::Merge(commit) => (
                "The integration target lacks proof for a merge.",
                format!(
                    "Git cannot repeat merge commit {commit} of reservation {id} with the same result in the reserved files, \
                     and cargo-berth cannot prove that the integration target has its work."
                ),
            ),
        };
        self.with_notices(summary, vec![notice])
    }

    /// Whether the `release` message already has the text of `unproved_work_exits`.
    const fn names_unproved_work_exits(&self) -> bool {
        matches!(
            self.payload.facts,
            OutputFacts::Release(ReleasePayload::EvidenceRevalidated {
                evidence: IntegrationEvidenceStatus::NotIntegrated,
                ..
            })
        )
    }

    /// Name the later work that a second release does not protect, or the cause.
    pub(crate) fn with_kept_tip_notices(self, notices: Vec<String>) -> Self {
        self.with_notices("The reservation keeps its protected tip.", notices)
    }

    /// Tell the user to keep the claim branch, because it can have work that the kept ref lacks.
    pub(crate) fn with_claim_branch_work(
        self,
        reservation_id: ReservationId,
        kept_tip: &GitObjectId,
        branch: &FullRefName,
    ) -> Self {
        self.with_notices(
            "The claim branch can have work that the kept ref does not protect.",
            vec![format!(
                "cargo-berth keeps commit {kept_tip} for reservation {reservation_id}. The branch {branch} can have other work of this reservation. Do not delete the branch until the integration target has that work."
            )],
        )
    }

    /// Explain why the recorded target does not have proof of the merge.
    /// Ask for a commit of uncommitted changes, name the branch with the work, or give the fetch
    /// command.
    pub(crate) fn with_unconfirmed_work(self, reason: String) -> Self {
        self.with_notices(
            "The recorded target is not confirmed to have the work of the reservation.",
            vec![reason],
        )
    }

    /// Report the branch and pending files. Add the reason unless the rewrite notice gives it.
    pub(crate) fn release_outstanding(
        reservation_id: ReservationId,
        pending_files: PendingFiles,
        marker: CoordinationRunMarkerRetirement,
        judged_branch: &JudgedBranch,
        reason: OpenReservationReason,
    ) -> Self {
        let mut message = judged_branch.open_message(reservation_id, &pending_files.reference);
        if pending_files.has_own() {
            let _ = write!(
                message,
                " Pending paths: {}.",
                joined_paths(&pending_files.own)
            );
        }
        if let Some(other_files) = pending_files.other_files() {
            let _ = write!(message, " {other_files}");
        }
        if let OpenReservationReason::Inline(reason) = reason {
            let _ = write!(message, " {reason}");
        }
        Self::release_in_state(
            ReleasePayload::Outstanding {
                reservation_id,
                pending_paths: pending_files.paths,
                marker,
            },
            FinishedRelease::Open,
            message,
        )
    }

    pub(crate) fn release_target_uncovered(
        reservation_id: ReservationId,
        target: IntegrationTarget,
        cause: CoverCause,
        mut alerts: Vec<Alert>,
    ) -> Self {
        let message = format!(
            "Target {} is uncovered; reservation {reservation_id} remains outstanding. {} Run `cargo-berth release {reservation_id}`.",
            target.short_name(),
            cause.step()
        );
        alert::record_missing_cover(&mut alerts, &target, reservation_id, cause);
        let finished_release = FinishedRelease::Unjudged(UnjudgedCause::TargetUncovered {
            target: target.clone(),
        });
        Self::release_in_state(
            ReleasePayload::TargetUncovered {
                reservation_id,
                target,
            },
            finished_release,
            message,
        )
        .with_alerts(alerts)
    }

    /// Select notices after either path can report a failed remote read.
    pub(crate) fn unread_target_notices(&self, upstreams: &TargetUpstreams) -> Vec<String> {
        match &self.payload.facts {
            OutputFacts::Release(ReleasePayload::TargetUnread {
                reservation_id,
                target,
                ..
            }) => upstreams.remaining_unread_notices(target, *reservation_id),
            _ => upstreams.unread_notices().collect(),
        }
    }

    /// Keep a reservation open when no remote read confirmed its merge.
    pub(crate) fn release_target_unread(
        reservation_id: ReservationId,
        unread: UnreadTargetUpstream,
    ) -> Self {
        let message = format!(
            "{unread} Reservation {reservation_id} stays open. {}",
            unread.release_step(reservation_id)
        );
        Self::release_in_state(
            ReleasePayload::TargetUnread {
                reservation_id,
                target: unread.target,
                reason: unread.reason,
            },
            FinishedRelease::Open,
            message,
        )
    }

    pub(crate) fn release_checkpointed(
        pending_files: PendingFiles,
        reservation_id: ReservationId,
        protected_tip: ProtectedReservationTip,
        trunk_oid: GitObjectId,
        marker: CoordinationRunMarkerRetirement,
        session_mapping_publication: SessionIdentityMappingPublication,
    ) -> Self {
        let message = checkpoint_release_message(
            reservation_id,
            &protected_tip,
            &trunk_oid,
            &pending_files,
            &session_mapping_publication,
        );
        Self::release_in_state(
            ReleasePayload::Checkpointed {
                pending_paths: pending_files.paths,
                reservation_id,
                protected_tip,
                trunk_oid,
                marker,
                session_mapping_publication,
            },
            FinishedRelease::Open,
            message,
        )
    }

    pub(crate) fn release_resnapshotted(
        pending_files: PendingFiles,
        reservation_id: ReservationId,
        protected_tip: ProtectedReservationTip,
        trunk_oid: GitObjectId,
        marker: CoordinationRunMarkerRetirement,
    ) -> Self {
        let message = format!(
            "Reservation {reservation_id} now retains protected tip {protected_tip}.{} The checkpoint is saved.",
            pending_files.differences(&trunk_oid)
        );
        Self::release_in_state(
            ReleasePayload::Resnapshotted {
                pending_paths: pending_files.paths,
                reservation_id,
                protected_tip,
                trunk_oid,
                marker,
            },
            FinishedRelease::Open,
            message,
        )
    }

    /// Report the evidence of an open reservation.
    pub(crate) fn release_evidence_revalidated(
        reservation_id: ReservationId,
        evidence: IntegrationEvidenceStatus,
        marker: CoordinationRunMarkerRetirement,
        target: &IntegrationTarget,
        protected_tip: &ProtectedReservationTip,
        diagnostic: &ReleaseDiagnostic,
        next_step: ReleaseNextStep,
    ) -> Self {
        let finished_release = match evidence {
            IntegrationEvidenceStatus::ObjectUnknown => {
                FinishedRelease::Unjudged(diagnostic.unjudged_cause())
            },
            IntegrationEvidenceStatus::NotIntegrated
            | IntegrationEvidenceStatus::Integrated { .. }
            | IntegrationEvidenceStatus::TrunkRewritten => FinishedRelease::Open,
        };
        let message = Self::release_evidence_message(
            reservation_id,
            &evidence,
            target,
            protected_tip,
            diagnostic,
            next_step,
        );
        Self::release_in_state(
            ReleasePayload::evidence_revalidated(reservation_id, evidence, marker),
            finished_release,
            message,
        )
    }

    fn release_evidence_message(
        reservation_id: ReservationId,
        evidence: &IntegrationEvidenceStatus,
        target: &IntegrationTarget,
        protected_tip: &ProtectedReservationTip,
        diagnostic: &ReleaseDiagnostic,
        next_step: ReleaseNextStep,
    ) -> String {
        let target = target.reference();
        match evidence {
            IntegrationEvidenceStatus::NotIntegrated => {
                let mut message = format!(
                    "Reservation {reservation_id} remains outstanding; its protected tip {protected_tip} is absent from {target}."
                );
                if matches!(next_step, ReleaseNextStep::Outcome) {
                    let _ = write!(
                        message,
                        " Run `cargo-berth integrate {reservation_id}`. {}",
                        unproved_work_exits(reservation_id)
                    );
                }
                message
            },
            IntegrationEvidenceStatus::Integrated { trunk_oid, .. } => format!(
                "Reservation {reservation_id} has integration evidence in integration target commit {trunk_oid}."
            ),
            IntegrationEvidenceStatus::TrunkRewritten => format!(
                "Reservation {reservation_id} is blocking again because {target} no longer contains protected tip {protected_tip}. Restore the tip on the target. Run `cargo-berth release {reservation_id}`."
            ),
            IntegrationEvidenceStatus::ObjectUnknown => {
                diagnostic.message(reservation_id, "remains outstanding")
            },
        }
    }

    pub(crate) fn release_reconciled_evidence(
        reservation_id: ReservationId,
        disposition: &ReleaseDisposition,
        evidence: IntegrationEvidenceStatus,
        target: &IntegrationTarget,
        protected_tip: &ProtectedReservationTip,
        diagnostic: &ReleaseDiagnostic,
    ) -> Self {
        let marker = CoordinationRunMarkerRetirement::AlreadyAbsent;
        let detail = ended_detail(reservation_id, disposition, &evidence, diagnostic);
        if let Some(message) = lost_integration_message(
            reservation_id,
            disposition,
            &evidence,
            target,
            protected_tip.as_ref(),
        ) {
            return Self::release_response(
                ReleasePayload::evidence_revalidated(reservation_id, evidence, marker),
                ReleaseReservationState::AlreadyEnded,
                message,
                BerthExit::BlockedByOrdering,
            )
            .with_checkpoint_detail(detail);
        }
        let message = if matches!(evidence, IntegrationEvidenceStatus::ObjectUnknown) {
            diagnostic.message(reservation_id, "was already released")
        } else {
            Self::release_evidence_message(
                reservation_id,
                &evidence,
                target,
                protected_tip,
                diagnostic,
                ReleaseNextStep::Outcome,
            )
        };
        Self::release_in_state(
            ReleasePayload::evidence_revalidated(reservation_id, evidence, marker),
            FinishedRelease::AlreadyEnded,
            message,
        )
        .with_checkpoint_detail(detail)
    }

    pub(crate) fn release_already_settled(
        reservation_id: ReservationId,
        disposition: ReleaseDisposition,
        evidence: IntegrationEvidenceStatus,
        target: &IntegrationTarget,
        work_commit: &GitObjectId,
        diagnostic: &ReleaseDiagnostic,
    ) -> Self {
        let lost =
            lost_integration_message(reservation_id, &disposition, &evidence, target, work_commit);
        let (exit_code, message) = match (&evidence, lost) {
            (_, Some(message)) => (BerthExit::BlockedByOrdering, message),
            (IntegrationEvidenceStatus::Integrated { trunk_oid, .. }, None) => (
                BerthExit::Clear,
                format!(
                    "Reservation {reservation_id} was already released. {}. Integration target commit {trunk_oid} still carries its integration evidence. This release changed nothing.",
                    release_outcome(&disposition)
                ),
            ),
            (IntegrationEvidenceStatus::ObjectUnknown, None) => (
                BerthExit::Clear,
                diagnostic.message(reservation_id, "was already released"),
            ),
            (_, None) => (
                BerthExit::Clear,
                already_released_message(reservation_id, &disposition),
            ),
        };
        let detail = ended_detail(reservation_id, &disposition, &evidence, diagnostic);
        Self::release_response(
            ReleasePayload::AlreadySettled {
                reservation_id,
                disposition,
                evidence: Some(evidence),
            },
            ReleaseReservationState::AlreadyEnded,
            message,
            exit_code,
        )
        .with_checkpoint_detail(detail)
    }

    /// Report a release of a reservation whose earlier disposition Git cannot verify.
    pub(crate) fn release_ended_without_evidence(
        reservation_id: ReservationId,
        disposition: ReleaseDisposition,
    ) -> Self {
        let message = already_released_message(reservation_id, &disposition);
        Self::already_settled_without_evidence(reservation_id, disposition, message)
    }

    fn already_settled_without_evidence(
        reservation_id: ReservationId,
        disposition: ReleaseDisposition,
        message: String,
    ) -> Self {
        Self::release_in_state(
            ReleasePayload::AlreadySettled {
                reservation_id,
                disposition,
                evidence: None,
            },
            FinishedRelease::AlreadyEnded,
            message,
        )
    }

    pub(crate) fn released(
        reservation_id: ReservationId,
        disposition: ReleaseDisposition,
        marker: CoordinationRunMarkerRetirement,
        session_mapping_publication: SessionIdentityMappingPublication,
    ) -> Self {
        let message = message_with_session_mapping_publication(
            release_message(reservation_id, &disposition),
            &session_mapping_publication,
        );
        Self::release_in_state(
            ReleasePayload::Released {
                reservation_id,
                disposition,
                marker,
                session_mapping_publication,
            },
            FinishedRelease::EndedNow,
            message,
        )
    }

    pub(crate) const fn records_release(&self) -> bool {
        matches!(
            self.payload.facts,
            OutputFacts::Release(ReleasePayload::Released { .. })
        )
    }

    /// A transaction can find an end after reconciliation listed the reservation as waiting.
    pub(crate) fn without_ended_waits(mut self, id: ReservationId) -> Self {
        match self.payload.release_reservation_state {
            Some(ReleaseReservationState::EndedNow) => {
                alert::remove_reservation_from_alerts(&mut self.payload.alerts, id, |_| true);
            },
            Some(ReleaseReservationState::AlreadyEnded) => {
                alert::remove_reservation_from_alerts(&mut self.payload.alerts, id, |alert| {
                    !matches!(alert, Alert::LostIntegrationEvidence(_))
                });
            },
            _ => {},
        }
        self
    }

    /// Only a new or replacement checkpoint needs another pass.
    pub(crate) const fn saved_checkpoint(&self) -> bool {
        matches!(
            self.payload.facts,
            OutputFacts::Release(
                ReleasePayload::Checkpointed { .. }
                    | ReleasePayload::Resnapshotted { .. }
                    | ReleasePayload::CheckpointedPendingPathsUnavailable { .. }
                    | ReleasePayload::ResnapshottedPendingPathsUnavailable { .. }
            )
        )
    }

    pub(crate) const fn needs_release_state(&self) -> bool {
        matches!(
            self.payload.release_reservation_state,
            None | Some(ReleaseReservationState::Unknown)
        )
    }

    /// Keep the reconciliation results when a journal read supplies the disposition.
    pub(crate) fn with_stored_release(
        self,
        id: ReservationId,
        disposition: ReleaseDisposition,
    ) -> Self {
        let message = recorded_release_summary(id, &disposition);
        let mut ended = Self::already_settled_without_evidence(id, disposition, message);
        ended.payload.alerts = self.payload.alerts;
        ended.maintenance_notice = self.maintenance_notice;
        ended
    }

    /// Only some release answers have a marker field.
    const fn release_marker_mut(&mut self) -> Option<&mut CoordinationRunMarkerRetirement> {
        match &mut self.payload.facts {
            OutputFacts::Release(
                ReleasePayload::Checkpointed { marker, .. }
                | ReleasePayload::CheckpointedPendingPathsUnavailable { marker, .. }
                | ReleasePayload::Resnapshotted { marker, .. }
                | ReleasePayload::ResnapshottedPendingPathsUnavailable { marker, .. }
                | ReleasePayload::Released { marker, .. }
                | ReleasePayload::EvidenceRevalidated { marker, .. }
                | ReleasePayload::Outstanding { marker, .. },
            ) => Some(marker),
            _ => None,
        }
    }

    const fn release_mapping_failure(&self) -> Option<&str> {
        let OutputFacts::Release(
            ReleasePayload::Checkpointed {
                session_mapping_publication,
                ..
            }
            | ReleasePayload::CheckpointedPendingPathsUnavailable {
                session_mapping_publication,
                ..
            }
            | ReleasePayload::Released {
                session_mapping_publication,
                ..
            },
        ) = &self.payload.facts
        else {
            return None;
        };
        match session_mapping_publication {
            SessionIdentityMappingPublication::Unavailable { diagnostic } => {
                Some(diagnostic.as_str())
            },
            _ => None,
        }
    }

    /// Use the alerts and maintenance result of the last complete reconciliation.
    pub(crate) fn after_checkpoint(
        mut self,
        mut second: Self,
        id: ReservationId,
        second_notices: &ReleasePassNotices,
    ) -> Self {
        let mut notices = Vec::new();
        for pass in [&self, &second] {
            if let CheckpointDetail::AcceptedFiles(text) = &pass.checkpoint_detail
                && !notices.contains(text)
            {
                notices.push(text.clone());
            }
        }
        let latest = match second_notices {
            ReleasePassNotices::Complete { .. } => &mut second,
            ReleasePassNotices::Incomplete => &mut self,
        };
        let alerts = take(&mut latest.payload.alerts);
        let maintenance = take(&mut latest.maintenance_notice);
        let first = self.release_marker_mut().cloned();
        // A reconciliation settlement supplies `AlreadyAbsent` without checking the marker.
        // Keep the first result when the second pass reports `AlreadyAbsent`.
        let later = second
            .release_marker_mut()
            .filter(|marker| !matches!(marker, CoordinationRunMarkerRetirement::AlreadyAbsent))
            .cloned();
        let first_failure = self.release_mapping_failure().map(str::to_owned);
        let mut answer = self.checkpoint_answer(second, id, &alerts);
        if let Some(diagnostic) = first_failure
            && answer.release_mapping_failure() != Some(diagnostic.as_str())
        {
            answer = answer.with_notices(
                "The first pass could not publish the session mapping.",
                vec![mapping_failure_notice(&diagnostic)],
            );
        }
        if let Some(field) = answer.release_marker_mut()
            && let Some(marker) = later.or_else(|| first.clone())
        {
            *field = marker;
        }
        if let Some(CoordinationRunMarkerRetirement::Unavailable { diagnostic }) = &first
            && answer.release_marker_mut().as_deref() != first.as_ref()
        {
            let summary = "The first pass reported an error for the coordination-run marker.";
            answer = answer.with_notices(summary, vec![format!("{summary} {diagnostic}")]);
        }
        answer.payload.alerts = alerts;
        answer.maintenance_notice = maintenance;
        answer.without_ended_waits(id).with_notices(
            "The checkpoint contains files that its reservation does not hold.",
            notices,
        )
    }

    /// A new checkpoint or an end replaces the first answer. An open reservation keeps its
    /// checkpoint.
    fn checkpoint_answer(mut self, mut second: Self, id: ReservationId, alerts: &[Alert]) -> Self {
        if second.saved_checkpoint() {
            let warning = "New commits arrived. cargo-berth did not compare the new checkpoint.";
            let notice = Self::release_retry_message(id, warning, &second.message);
            return second.with_notices("The checkpoint changed.", vec![notice]);
        }
        match second.payload.release_reservation_state {
            Some(ReleaseReservationState::Open { .. }) => {
                let comparison = second.checkpoint_comparison(id, alerts, &self.message);
                if !matches!(second.checkpoint_detail, CheckpointDetail::Unjudged(_)) {
                    self.use_compared_paths(second.payload.facts);
                }
                self.with_notices("The checkpoint is saved.", vec![comparison])
            },
            None | Some(ReleaseReservationState::Unknown) => {
                let comparison = second.checkpoint_comparison(id, alerts, "");
                second.message = format!(
                    "The checkpoint is saved. The reservation state is unknown. {comparison}"
                );
                second.presentation = engine_result_presentation(
                    "The reservation state is unknown.",
                    &second.message,
                );
                second.with_release_reservation_state_or_unknown()
            },
            Some(ReleaseReservationState::AlreadyEnded | ReleaseReservationState::EndedNow) => {
                second.ended_during_release(id)
            },
            Some(ReleaseReservationState::NotFound) => second,
        }
    }

    /// Keep the checkpoint status and use the files from the comparison when available.
    fn use_compared_paths(&mut self, comparison: OutputFacts) {
        let OutputFacts::Release(
            ReleasePayload::Outstanding { pending_paths, .. }
            | ReleasePayload::EvidenceRevalidated {
                pending_paths: Some(pending_paths),
                ..
            },
        ) = comparison
        else {
            return;
        };
        if let OutputFacts::Release(
            ReleasePayload::Checkpointed {
                pending_paths: paths,
                ..
            }
            | ReleasePayload::Resnapshotted {
                pending_paths: paths,
                ..
            },
        ) = &mut self.payload.facts
        {
            *paths = pending_paths;
        }
    }

    /// The first pass saved a checkpoint, so the reservation was open at the start.
    fn ended_during_release(mut self, id: ReservationId) -> Self {
        if self.exit_code != BerthExit::Clear {
            return self;
        }
        let end =
            |outcome: &str| format!("Reservation {id} ended while this release ran. {outcome}.");
        self.message = match &self.payload.facts {
            OutputFacts::Release(ReleasePayload::Released {
                disposition,
                session_mapping_publication,
                ..
            }) => message_with_session_mapping_publication(
                end(&release_outcome(disposition)),
                session_mapping_publication,
            ),
            OutputFacts::Release(ReleasePayload::AlreadySettled { disposition, .. }) => {
                end(&release_outcome(disposition))
            },
            _ => {
                let (CheckpointDetail::Ended(outcome)
                | CheckpointDetail::EndedWithoutEvidence { outcome, .. }) = &self.checkpoint_detail
                else {
                    return self;
                };
                end(outcome)
            },
        };
        if let CheckpointDetail::EndedWithoutEvidence {
            diagnostic: detail, ..
        } = &self.checkpoint_detail
        {
            self.message.push(' ');
            self.message.push_str(detail);
        }
        self.payload.release_reservation_state = Some(ReleaseReservationState::EndedNow);
        self.presentation = engine_result_presentation(
            &format!("cargo-berth updated reservation {id}."),
            &self.message,
        );
        self
    }

    /// A checkpoint without pending paths already gives the retry command.
    fn release_retry_message(id: ReservationId, cause: &str, prior_message: &str) -> String {
        let retry = format!("Run `cargo-berth release {id}`.");
        if prior_message.contains(&retry) {
            cause.to_owned()
        } else {
            format!("{cause} {retry}")
        }
    }

    /// Remove the [`ReleaseDiagnostic::retry_step`] from `cause` if `prior_message` has the
    /// command.
    ///
    /// Also remove the sentence of [`release_after_landing`] if either text has the
    /// command. [`ReleaseDiagnostic::RemovedHolderWithKeptWork`] has no retry step, so `cause` can
    /// keep that sentence.
    fn checkpoint_recovery(id: ReservationId, cause: &str, prior_message: &str) -> String {
        let retry = ReleaseDiagnostic::retry_step(id);
        let prior_retry = prior_message.contains(&format!("`cargo-berth release {id}`"));
        let recovery = if prior_retry || cause.contains(&retry) {
            cause.replace(&format!(" {}", release_after_landing(id)), "")
        } else {
            cause.to_owned()
        };
        if prior_retry {
            recovery.replace(&retry, "")
        } else {
            recovery
        }
    }

    /// Use the comparison of the second pass, or name the cause and the next command.
    fn checkpoint_comparison(
        &self,
        id: ReservationId,
        alerts: &[Alert],
        prior_message: &str,
    ) -> String {
        let failure = "cargo-berth could not find out if the integration target has the work of the checkpoint.";
        if matches!(self.checkpoint_detail, CheckpointDetail::BusyLedger) {
            return Self::release_retry_message(
                id,
                &format!("{failure} The ledger lock is busy."),
                prior_message,
            );
        }
        if let CheckpointDetail::Unjudged(cause) = &self.checkpoint_detail {
            let recovery = Self::checkpoint_recovery(id, cause, prior_message);
            return format!("{failure} Reservation {id} remains outstanding. {recovery}");
        }
        match &self.payload.facts {
            OutputFacts::Release(ReleasePayload::EvidenceRevalidated {
                evidence: IntegrationEvidenceStatus::ObjectUnknown,
                ..
            }) => {
                let recovery = Self::checkpoint_recovery(id, &self.message, prior_message);
                format!("{failure} {recovery}")
            },
            OutputFacts::Release(ReleasePayload::TargetUnread { .. }) => {
                format!("{failure} {}", self.message)
            },
            OutputFacts::Release(
                ReleasePayload::TargetUncovered { .. }
                | ReleasePayload::Outstanding { .. }
                | ReleasePayload::EvidenceRevalidated { .. },
            ) => self.message.clone(),
            _ => {
                let cause = &self.message;
                if cause.is_empty() && let Some(missing) = alerts.iter().find(|alert| {
                    matches!(alert, Alert::TargetMissing { reservation_id, .. } if *reservation_id == id)
                }) {
                    return format!("{failure} {missing}");
                }
                if cause.contains("`cargo-berth ") || cause.contains("`git ") {
                    format!("{failure} {cause}")
                } else {
                    Self::release_retry_message(id, &format!("{failure} {cause}"), prior_message)
                }
            },
        }
    }

    /// Build the response of a `release` that finished.
    ///
    /// [`FinishedRelease`] selects the [`BerthExit`], and it becomes the
    /// [`ReleaseReservationState`] of the response.
    fn release_in_state(
        release_payload: ReleasePayload,
        finished_release: FinishedRelease,
        message: String,
    ) -> Self {
        let exit_code = finished_release.exit_code();
        Self::release_response(release_payload, finished_release.into(), message, exit_code)
    }

    fn release_response(
        release_payload: ReleasePayload,
        release_reservation_state: ReleaseReservationState,
        message: String,
        exit_code: BerthExit,
    ) -> Self {
        let reservation_id = release_payload.reservation_id();
        let status = release_payload.output_status();
        let summary = format!("cargo-berth updated reservation {reservation_id}.");
        let presentation = engine_result_presentation(&summary, &message);
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Release,
            status,
            exit_code,
            reservations: vec![reservation_id],
            blocked_by: Vec::new(),
            message,
            presentation,
            payload: OutputPayload::from_facts(OutputFacts::Release(release_payload)),
        }
        .with_release_reservation_state(release_reservation_state)
    }

    /// Set [`OutputPayload::release_reservation_state`], which states what `release` knows about
    /// its reservation.
    pub(crate) fn with_release_reservation_state(
        mut self,
        release_reservation_state: ReleaseReservationState,
    ) -> Self {
        self.payload.release_reservation_state = Some(release_reservation_state);
        self
    }

    /// Give a `release` failure without a [`ReleaseReservationState`] the state
    /// [`ReleaseReservationState::Unknown`].
    pub(crate) fn with_release_reservation_state_or_unknown(mut self) -> Self {
        self.payload
            .release_reservation_state
            .get_or_insert(ReleaseReservationState::Unknown);
        self
    }

    /// Report a checkpoint when release cannot list the pending paths.
    pub(crate) fn checkpointed_without_pending_paths(
        reservation_id: ReservationId,
        protected_tip: ProtectedReservationTip,
        trunk_oid: GitObjectId,
        marker: CoordinationRunMarkerRetirement,
        session_mapping_publication: SessionIdentityMappingPublication,
        worktree_root: &CanonicalWorktreeRoot,
        cause: &PendingPathsUnavailableCause,
    ) -> Self {
        let message = message_with_session_mapping_publication(
            format!(
                "Reservation {reservation_id} is outstanding at protected tip {protected_tip}. The checkpoint is saved. Cannot list pending paths for worktree {worktree_root} because {cause}. Restore access to the worktree. Run `cargo-berth release {reservation_id}`."
            ),
            &session_mapping_publication,
        );
        Self::release_in_state(
            ReleasePayload::CheckpointedPendingPathsUnavailable {
                reservation_id,
                protected_tip,
                trunk_oid,
                marker,
                session_mapping_publication,
            },
            FinishedRelease::Open,
            message,
        )
    }

    /// Report a replacement checkpoint when release cannot list the pending paths.
    pub(crate) fn resnapshotted_without_pending_paths(
        reservation_id: ReservationId,
        protected_tip: ProtectedReservationTip,
        trunk_oid: GitObjectId,
        marker: CoordinationRunMarkerRetirement,
        worktree_root: &CanonicalWorktreeRoot,
        cause: &PendingPathsUnavailableCause,
    ) -> Self {
        let message = format!(
            "Reservation {reservation_id} now retains protected tip {protected_tip}. The checkpoint is saved. Cannot list pending paths for worktree {worktree_root} because {cause}. Restore access to the worktree. Run `cargo-berth release {reservation_id}`."
        );
        Self::release_in_state(
            ReleasePayload::ResnapshottedPendingPathsUnavailable {
                reservation_id,
                protected_tip,
                trunk_oid,
                marker,
            },
            FinishedRelease::Open,
            message,
        )
    }

    /// Build a successful recovery response.
    pub(crate) fn resolved(resolve_payload: ResolvePayload) -> Self {
        let (reservation_id, status, message) = match &resolve_payload {
            ResolvePayload::RecordedNow {
                reservation_id,
                incident_id,
            } => (
                *reservation_id,
                OutputStatus::IncursionResolved,
                format!("Incursion incident {incident_id} was recorded as resolved."),
            ),
            ResolvePayload::AlreadyRecordedBySameCoordinationActor {
                reservation_id,
                incident_id,
            } => (
                *reservation_id,
                OutputStatus::IncursionResolved,
                format!(
                    "Incursion incident {incident_id} was already resolved by this worktree coordination run."
                ),
            ),
            ResolvePayload::AlreadyRecordedByDifferentCoordinationActor {
                reservation_id,
                incident_id,
                resolving_worktree_id,
                resolving_coordination_run_id,
                resolution_event_id,
                resolved_at,
            } => {
                return Self::incursion_resolution_recorded_by_different_actor(
                    *reservation_id,
                    *incident_id,
                    *resolving_worktree_id,
                    *resolving_coordination_run_id,
                    *resolution_event_id,
                    resolved_at.clone(),
                );
            },
            ResolvePayload::EveryIncursionResolved {
                reservation_id,
                incident_ids,
            } => (
                *reservation_id,
                OutputStatus::IncursionResolved,
                format!(
                    "Every incursion incident outstanding for reservation {reservation_id} is resolved: {}.",
                    incident_ids
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ),
            ResolvePayload::Recovered {
                reservation_id,
                worktree_id,
            } => (
                *reservation_id,
                OutputStatus::Recovered,
                format!("Reservation {reservation_id} is recovered in worktree {worktree_id}."),
            ),
            ResolvePayload::Released {
                reservation_id,
                disposition,
                session_mapping_publication,
            } => (
                *reservation_id,
                release_disposition_status(disposition),
                message_with_session_mapping_publication(
                    match disposition {
                        ReleaseDisposition::KeptOnBranch(reason) => format!(
                            "Reservation {reservation_id} released, and its work kept: {reason}."
                        ),
                        ReleaseDisposition::Integrated
                        | ReleaseDisposition::RewrittenIntegration(_)
                        | ReleaseDisposition::Abandoned(_)
                        | ReleaseDisposition::RetiredOrphan(_)
                        | ReleaseDisposition::UnchangedScopes(_) => {
                            release_message(*reservation_id, disposition)
                        },
                    },
                    session_mapping_publication,
                ),
            ),
        };
        let summary = format!("cargo-berth resolved reservation {reservation_id}.");
        let presentation = engine_result_presentation(&summary, &message);
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Resolve,
            status,
            exit_code: BerthExit::Clear,
            reservations: vec![reservation_id],
            blocked_by: Vec::new(),
            message,
            presentation,
            payload: OutputPayload::from_facts(OutputFacts::Resolve(resolve_payload)),
        }
    }

    /// Build a typed rejection for an incident resolved by another coordination actor.
    pub(crate) fn incursion_resolution_recorded_by_different_actor(
        reservation_id: ReservationId,
        incident_id: IncursionIncidentId,
        resolving_worktree_id: WorktreeId,
        resolving_coordination_run_id: CoordinationRunId,
        resolution_event_id: EventId,
        resolved_at: RecordedAt,
    ) -> Self {
        let message = format!(
            "Incursion incident {incident_id} was already resolved by worktree {resolving_worktree_id} in coordination run {resolving_coordination_run_id}, event {resolution_event_id} at {resolved_at}. Run `cargo-berth board --reservation {reservation_id} --json` to inspect the resolution."
        );
        let presentation = engine_result_presentation(
            "cargo-berth rejected a duplicate incursion resolution.",
            &message,
        );
        Self {
            output_contract_version: OUTPUT_CONTRACT_VERSION,
            checkpoint_detail: CheckpointDetail::None,
            maintenance_notice: MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb: CommandVerb::Resolve,
            status: OutputStatus::InvalidInput,
            exit_code: BerthExit::UsageError,
            reservations: vec![reservation_id],
            blocked_by: Vec::new(),
            message,
            presentation,
            payload: OutputPayload::from_facts(OutputFacts::Resolve(
                ResolvePayload::AlreadyRecordedByDifferentCoordinationActor {
                    reservation_id,
                    incident_id,
                    resolving_worktree_id,
                    resolving_coordination_run_id,
                    resolution_event_id,
                    resolved_at,
                },
            )),
        }
    }

    /// Build a successful activity-renewal response.
    pub(crate) fn renewed(reservation_id: ReservationId) -> Self {
        Self {
            output_contract_version:   OUTPUT_CONTRACT_VERSION,
            checkpoint_detail:         CheckpointDetail::None,
            maintenance_notice:        MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb:                      CommandVerb::Renew,
            status:                    OutputStatus::Renewed,
            exit_code:                 BerthExit::Clear,
            reservations:              vec![reservation_id],
            blocked_by:                Vec::new(),
            message:                   format!(
                "Reservation {reservation_id} activity was renewed."
            ),
            presentation:              EnvelopePresentation::nothing_to_show(),
            payload:                   OutputPayload::from_facts(OutputFacts::Renew(
                RenewPayload { reservation_id },
            )),
        }
    }

    /// Build the successful response for an integration-target replacement.
    pub(crate) fn retargeted(reservation_id: ReservationId, target: TargetView) -> Self {
        Self {
            output_contract_version:   OUTPUT_CONTRACT_VERSION,
            checkpoint_detail:         CheckpointDetail::None,
            maintenance_notice:        MaintenanceNotice::None,
            automatic_release_notices: Vec::new(),
            verb:                      CommandVerb::Retarget,
            status:                    OutputStatus::Retargeted,
            exit_code:                 BerthExit::Clear,
            reservations:              vec![reservation_id],
            blocked_by:                Vec::new(),
            message:                   format!(
                "Reservation {reservation_id} now targets {}.",
                target.short_name
            ),
            presentation:              EnvelopePresentation::nothing_to_show(),
            payload:                   OutputPayload::from_facts(OutputFacts::Retarget(
                RetargetPayload {
                    reservation_id,
                    target,
                },
            )),
        }
    }

    /// The verb this response is recorded under.
    #[cfg(test)]
    pub(crate) const fn verb(&self) -> CommandVerb { self.verb }

    /// Whether a lock deferred the maintenance of a retention ref, so the next reconciliation must
    /// try it again.
    pub(crate) const fn has_deferred_maintenance(&self) -> bool {
        matches!(self.maintenance_notice, MaintenanceNotice::Deferred(_))
    }

    /// Keep maintenance typed until the selected output boundary renders it.
    pub(crate) fn with_retention_maintenance(mut self, maintenance: &RetentionMaintenance) -> Self {
        if matches!(self.maintenance_notice, MaintenanceNotice::None)
            && let RetentionMaintenance::Deferred(lock) = maintenance
        {
            self.maintenance_notice = MaintenanceNotice::Deferred(lock.clone());
        }
        self
    }

    /// Publish only releases appended by this reconciliation, never replayed history.
    pub(crate) fn with_automatic_releases(mut self, settlements: &[ReconciledSettlement]) -> Self {
        self.automatic_release_notices
            .extend(automatic_release_notices(settlements));
        self
    }

    /// Explain why each stale reservation stays open and how the owner can end it.
    pub(crate) fn with_stale_unlanded_work(
        self,
        reservations: &[StaleUnlandedReservation],
    ) -> Self {
        let heading = if reservations
            .iter()
            .all(|item| matches!(item.protection, StaleProtection::Released(_)))
        {
            "A stale reservation still protects released work."
        } else {
            "A stale reservation stays open."
        };
        self.with_notices(heading, stale_unlanded_notices(reservations))
    }

    /// State the commits of ended reservations that only a cargo-berth ref keeps.
    pub(crate) fn with_kept_work(self, messages: Vec<String>) -> Self {
        self.with_notices(KEPT_WORK_SUMMARY, messages)
    }

    /// State each target branch that the command could not read or compared only locally.
    pub(crate) fn with_target_upstreams(self, target_upstreams: &TargetUpstreams) -> Self {
        self.with_target_notices(target_upstreams.notices())
    }

    /// Give the next step for an unconfirmed merge or an orphan without a cover.
    pub(crate) fn with_blocking_holder_notices(self, report: &ReconciliationReport) -> Self {
        let (OutputFacts::Check(CheckPayload::Blocked { conflicts, .. })
        | OutputFacts::Claim(ClaimPayload::Blocked { conflicts, .. })) = &self.payload.facts
        else {
            return self;
        };
        let others;
        let conflicts = if self.has_recovery() {
            others = Self::other_conflicts(conflicts, &self.payload.alerts);
            &others
        } else {
            conflicts
        };
        let notices = report.unconfirmed_merges(conflicts);
        let orphans = report.journal_snapshot.reservations()
            .iter()
            .filter(|reservation| report.can_check_orphan_retirement(reservation, conflicts))
            .map(Reservation::id)
            .map(|id| format!(
                "Reservation {id} has no worktree. Run `cargo-berth board` to check whether it can retire."
            ))
            .collect();
        self.with_target_notices(notices)
            .with_notices("An orphan blocks this request.", orphans)
    }

    fn with_target_notices(self, notices: Vec<String>) -> Self {
        self.with_notices(
            "cargo-berth checked the target branch of a merged reservation.",
            notices,
        )
    }

    /// Add lines to the message, each with its own presentation block.
    fn with_notices(mut self, summary: &str, notices: Vec<String>) -> Self {
        if notices.is_empty() {
            return self;
        }
        let mut blocks = self.rendered_blocks();
        for notice in notices {
            let _ = write!(self.message, "\n{notice}");
            blocks.push(presentation::engine_message_block(summary, &notice));
        }
        self.presentation = rendered_blocks_presentation(blocks);
        self
    }

    fn rendered_blocks(&self) -> Vec<RenderedOutputBlock> {
        match &self.presentation {
            EnvelopePresentation::RenderedBlocks { blocks } => blocks.as_slice().to_vec(),
            EnvelopePresentation::NotProvided | EnvelopePresentation::NothingToShow => Vec::new(),
        }
    }

    fn published_message(&self) -> String {
        let message = match &self.maintenance_notice {
            MaintenanceNotice::None => self.message.clone(),
            MaintenanceNotice::Deferred(lock) => {
                format!("{}\n{}", self.message, lock.maintenance_notice())
            },
        };
        std::iter::once(message)
            .chain(self.automatic_release_notices.iter().cloned())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn published_presentation(&self) -> EnvelopePresentation {
        if matches!(self.maintenance_notice, MaintenanceNotice::None)
            && self.automatic_release_notices.is_empty()
        {
            return self.presentation.clone();
        }
        let mut blocks = self.rendered_blocks();
        if let MaintenanceNotice::Deferred(lock) = &self.maintenance_notice {
            blocks.push(presentation::engine_message_block(
                lock.summary(),
                &lock.maintenance_notice(),
            ));
        }
        for notice in &self.automatic_release_notices {
            blocks.push(presentation::engine_message_block(
                "cargo-berth released a reservation automatically.",
                notice,
            ));
        }
        rendered_blocks_presentation(blocks)
    }

    pub(crate) fn with_repair_error(self, error: &std::io::Error) -> Self {
        self.with_notices(
            "cargo-berth could not repair a checkout entry.",
            vec![error.to_string()],
        )
    }

    fn has_recovery(&self) -> bool {
        self.payload
            .alerts
            .iter()
            .any(|a| matches!(a, Alert::HolderWithoutCheckout { caller: true, .. }))
    }

    pub(crate) fn for_edit_hook(mut self) -> Self {
        let recovery = self.has_recovery();
        if recovery
            || matches!(
                self.payload.facts,
                OutputFacts::Check(CheckPayload::Blocked { .. })
            )
        {
            self.presentation.edit_heading(recovery);
        }
        self
    }

    fn other_conflicts(
        conflicts: &[ReservationConflict],
        recovery: &[Alert],
    ) -> Vec<ReservationConflict> {
        conflicts.iter().filter(|c| !recovery.iter().any(|a| matches!(a,
            Alert::HolderWithoutCheckout { caller: true, reservation_id, .. } if *reservation_id == c.reservation_id
        ))).cloned().collect()
    }

    fn recovery_refusal(&mut self, recovery: &[Alert]) {
        let mut detail = recovery
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n\n");
        match &self.payload.facts {
            OutputFacts::Claim(ClaimPayload::Blocked {
                conflicts,
                approver,
            }) => {
                let others = Self::other_conflicts(conflicts, recovery);
                if !others.is_empty() {
                    let _ = write!(
                        detail,
                        "\n\n{}",
                        blocked_claim_refusal_detail(&others, approver.as_ref())
                    );
                }
            },
            OutputFacts::Check(CheckPayload::Blocked {
                scopes,
                conflicts,
                approver,
            }) => {
                let others = Self::other_conflicts(conflicts, recovery);
                if !others.is_empty() {
                    let _ = write!(
                        detail,
                        "\n\n{}",
                        blocked_edit_refusal_detail(scopes, &others, approver.as_ref())
                    );
                }
            },
            _ if self.status == OutputStatus::HolderUnread => {
                let _ = write!(detail, "\n\n{}", self.message);
            },
            _ => {},
        }
        let heading = format!("cargo-berth refused this {}.", self.verb.as_str());
        self.presentation = engine_result_presentation(&heading, &detail);
        self.message = detail;
    }

    /// Add the alerts for this request to the presentation and the payload.
    pub(crate) fn with_caller_alerts(mut self, alerts: Vec<Alert>) -> Self {
        if alerts.is_empty() {
            return self;
        }
        if alerts
            .iter()
            .all(|a| matches!(a, Alert::HolderWithoutCheckout { caller: true, .. }))
        {
            self.recovery_refusal(&alerts);
            self.payload.alerts.extend(alerts);
            return self;
        }
        let first = self.payload.alerts.len();
        self.payload.alerts.extend(alerts);
        self.append_caller_blocks(first);
        self
    }

    fn append_caller_blocks(&mut self, first: usize) {
        let mut alerts = self.payload.alerts[first..]
            .iter()
            .filter(|alert| self.shows_caller_alert(alert))
            .peekable();
        if alerts.peek().is_none() {
            return;
        }
        let mut blocks = self.rendered_blocks();
        // A transfer can remove the alert from the payload after this block is complete.
        blocks.extend(alerts.map(|alert| {
            let summary = match (self.verb, alert) {
                (
                    CommandVerb::Check,
                    Alert::UncoveredWork {
                        comparison: UncoveredComparison::Changed { .. },
                        ..
                    },
                ) => SAVED_WORK_SYSTEM_MESSAGE.to_owned(),
                _ => alert.summary(),
            };
            presentation::engine_message_block(&summary, &alert.to_string())
        }));
        self.presentation = rendered_blocks_presentation(blocks);
    }

    /// The edit hook shows all caller alerts. Bash has its own unread holder notice.
    pub(crate) const fn shows_caller_alert(&self, alert: &Alert) -> bool {
        match self.verb {
            CommandVerb::Drift => matches!(alert, Alert::UncoveredWork { .. }),
            _ => alert.for_caller(),
        }
    }

    /// Show each summary once in block order in `systemMessage`.
    /// Keep the full warnings in `additionalContext`.
    pub(crate) fn edit_system_message(&self, blocks: &[RenderedOutputBlock]) -> String {
        debug_assert_eq!(self.exit_code(), BerthExit::Clear);
        let mut seen = HashSet::new();
        blocks
            .iter()
            .map(|block| block.summary.replace(['\r', '\n'], " "))
            .filter(|summary| seen.insert(summary.clone()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn caller_alerts(&self) -> impl Iterator<Item = &Alert> {
        self.payload
            .alerts
            .iter()
            .filter(|alert| self.shows_caller_alert(alert))
    }

    pub(crate) fn caller_alert_heading(&self, default: &'static str) -> &'static str {
        let mut heading = default;
        for alert in self.caller_alerts() {
            if let Alert::UncoveredWork { comparison, .. } = alert {
                match comparison {
                    UncoveredComparison::Changed { .. } => return SAVED_WORK_SYSTEM_MESSAGE,
                    UncoveredComparison::Failed { .. } => {
                        heading = Alert::FAILED_COMPARISON_SUMMARY;
                    },
                }
            }
        }
        heading
    }

    pub(crate) fn caller_alert_text(&self) -> Option<String> {
        let texts = self
            .caller_alerts()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        (!texts.is_empty()).then(|| texts.join("\n"))
    }

    /// Attach alerts derived by the reconciliation that preceded this command.
    ///
    /// `Alert::for_caller` keeps `Alert::HolderUnread` and `Alert::UncoveredWork` for this request.
    pub(crate) fn with_alerts(mut self, alerts: Vec<Alert>) -> Self {
        self.payload.alerts.retain(Alert::for_caller);
        self.payload.alerts.extend(alerts);
        if let OutputFacts::Check(CheckPayload::Clear { acquisition, .. })
        | OutputFacts::Claim(ClaimPayload::Acquired { acquisition, .. }) = &self.payload.facts
        {
            for &id in &acquisition.transferred_holds {
                alert::remove_reservation_from_alerts(&mut self.payload.alerts, id, |_| true);
            }
        }
        if matches!(self.payload.facts, OutputFacts::Drift(_)) {
            self.refresh_post_tool_use_presentation();
            self.append_caller_blocks(0);
        }
        self
    }

    fn refresh_post_tool_use_presentation(&mut self) {
        match self.primary_post_tool_use_rendering() {
            Ok(PostToolUseRendering::NoFeedback) => {
                self.presentation = EnvelopePresentation::nothing_to_show();
            },
            Ok(PostToolUseRendering::Feedback {
                summary, detail, ..
            }) => {
                self.presentation
                    .replace_with(presentation::engine_message_block(&summary, &detail));
            },
            Err(UndecidedIncursions) => {
                self.presentation = match &self.payload.facts {
                    OutputFacts::Drift(DriftOutcome::Checked(report)) => {
                        drift_non_incursion_presentation(report, &self.payload.alerts)
                    },
                    OutputFacts::Drift(DriftOutcome::NotChecked { .. })
                    | OutputFacts::NoFacts
                    | OutputFacts::Init(_)
                    | OutputFacts::ProjectionRepair(_)
                    | OutputFacts::JournalCompaction(_)
                    | OutputFacts::Reinitialize(_)
                    | OutputFacts::Board(_)
                    | OutputFacts::Reservation(_)
                    | OutputFacts::ReplayFailure(_)
                    | OutputFacts::FirstTouchReservationSelection(_)
                    | OutputFacts::Check(_)
                    | OutputFacts::Claim(_)
                    | OutputFacts::Release(_)
                    | OutputFacts::Sequence(_)
                    | OutputFacts::Integrate(_)
                    | OutputFacts::Resolve(_)
                    | OutputFacts::Renew(_)
                    | OutputFacts::Retarget(_)
                    | OutputFacts::CoordinationIdentity(_)
                    | OutputFacts::Identity(_) => engine_result_presentation(
                        "cargo-berth rejected an unexpected live-incursion presentation request.",
                        &self.message,
                    ),
                };
            },
        }
    }

    /// Add each durable alert that the checkpoint message does not already give.
    pub(crate) fn render_text(&self) -> String {
        let mut rendered = self.published_message();
        if let OutputFacts::Board(board) = &self.payload.facts {
            for marker_name in board.recovered_bypass_marker_names() {
                let _ = write!(
                    rendered,
                    "\nRecovered bypass marker {marker_name}: a bypass recorded earlier while the journal was unwritable has now been filed in the journal."
                );
            }
        }
        for alert in &self.payload.alerts {
            let text = alert.to_string();
            if (self.saved_checkpoint()
                || matches!(alert, Alert::HolderWithoutCheckout { caller: true, .. }))
                && self.message.contains(&text)
            {
                continue;
            }
            rendered.push('\n');
            rendered.push_str(&text);
        }
        rendered
    }

    /// State a coordination-identity rejection in the terms of the verb that hit it.
    const fn coordination_identity_summary(&self) -> &'static str {
        match self.verb {
            CommandVerb::Check => {
                "cargo-berth rejected this edit under the current coordination identity."
            },
            CommandVerb::Board => {
                "cargo-berth rejected this SessionStart read under the current coordination identity."
            },
            CommandVerb::Drift => {
                "cargo-berth rejected drift under the current coordination identity."
            },
            CommandVerb::Init
            | CommandVerb::Claim
            | CommandVerb::Release
            | CommandVerb::Sequence
            | CommandVerb::Integrate
            | CommandVerb::Resolve
            | CommandVerb::Renew
            | CommandVerb::Retarget
            | CommandVerb::Identity => {
                "cargo-berth rejected this command under the current coordination identity."
            },
        }
    }

    /// Render an installed-engine `PostToolUse` result without reparsing its serialized envelope.
    pub(crate) fn post_tool_use_rendering(
        &self,
    ) -> Result<PostToolUseRendering, UndecidedIncursions> {
        self.primary_post_tool_use_rendering()
            .map(|rendering| self.with_maintenance_rendering(rendering))
    }

    fn primary_post_tool_use_rendering(&self) -> Result<PostToolUseRendering, UndecidedIncursions> {
        let rendering = match &self.payload.facts {
            OutputFacts::Drift(DriftOutcome::Checked(report)) => self.post_tool_use_drift_rendering(report)?,
            OutputFacts::Drift(DriftOutcome::NotChecked { .. }) => PostToolUseRendering::NoFeedback,
            OutputFacts::ReplayFailure(failure) => {
                let summary = match self.verb {
                    CommandVerb::Check => LEDGER_UNREADABLE_FAIL_OPEN_MESSAGE,
                    CommandVerb::Board => {
                        "cargo-berth stopped on invalid reservation history at SessionStart."
                    },
                    CommandVerb::Drift => {
                        "cargo-berth stopped on invalid reservation history after Bash."
                    },
                    CommandVerb::Init
                    | CommandVerb::Claim
                    | CommandVerb::Release
                    | CommandVerb::Sequence
                    | CommandVerb::Integrate
                    | CommandVerb::Resolve
                    | CommandVerb::Renew
                    | CommandVerb::Retarget
                    | CommandVerb::Identity => {
                        "cargo-berth stopped on invalid reservation history."
                    },
                };
                let block = presentation::replay_failure_block(
                    summary,
                    &failure.rendered_reason(),
                    &failure.rendered_subject(),
                    &failure.journal,
                );
                PostToolUseRendering::Feedback {
                    summary: block.summary,
                    detail:  block.detail,
                    effect:  FeedbackEffect::stop(StopCause::HistoryUnreadable),
                }
            },
            OutputFacts::CoordinationIdentity(
                CoordinationIdentityRejection::SessionWorktreeMismatch(rejection),
            ) if !rejection.leaves_work_unchecked() => PostToolUseRendering::NoFeedback,
            OutputFacts::CoordinationIdentity(rejection) => {
                let block = presentation::coordination_identity_block(
                    self.coordination_identity_summary(),
                    rejection.wire_kind(),
                    &self.message,
                );
                PostToolUseRendering::Feedback {
                    summary: block.summary,
                    detail:  block.detail,
                    effect:  FeedbackEffect::Notice,
                }
            },
            OutputFacts::FirstTouchReservationSelection(
                FirstTouchReservationSelectionPayload::AmbiguousActiveRunReservations { .. },
            ) => PostToolUseRendering::Feedback {
                summary: "cargo-berth could not select one active reservation for first-touch attribution."
                    .to_owned(),
                detail:  attribution_required_line(&self.message),
                effect:  FeedbackEffect::stop(StopCause::AttributionRequired),
            },
            OutputFacts::NoFacts if matches!(self.status, OutputStatus::Unconfigured) => {
                PostToolUseRendering::NoFeedback
            },
            OutputFacts::NoFacts => self.stated_condition_rendering(),
            OutputFacts::Init(_)
            | OutputFacts::ProjectionRepair(_)
            | OutputFacts::JournalCompaction(_)
            | OutputFacts::Reinitialize(_)
            | OutputFacts::Board(_)
            | OutputFacts::Reservation(_)
            | OutputFacts::Check(_)
            | OutputFacts::Claim(_)
            | OutputFacts::Release(_)
            | OutputFacts::Sequence(_)
            | OutputFacts::Integrate(_)
            | OutputFacts::Resolve(_)
            | OutputFacts::Renew(_)
            | OutputFacts::Retarget(_)
            | OutputFacts::Identity(_) => PostToolUseRendering::Feedback {
                summary: "cargo-berth rejected an unexpected PostToolUse response.".to_owned(),
                detail:  self.message.clone(),
                effect:  FeedbackEffect::Notice,
            },
        };
        Ok(rendering)
    }

    fn with_maintenance_rendering(&self, rendering: PostToolUseRendering) -> PostToolUseRendering {
        let mut notices = self.automatic_release_notices.clone();
        let mut summary = "cargo-berth released a reservation automatically.";
        if let MaintenanceNotice::Deferred(lock) = &self.maintenance_notice {
            if notices.is_empty() {
                summary = lock.summary();
            }
            notices.push(lock.maintenance_notice());
        }
        if notices.is_empty() {
            return rendering;
        }
        let notice = notices.join("\n");
        match rendering {
            PostToolUseRendering::NoFeedback => PostToolUseRendering::Feedback {
                summary: summary.to_owned(),
                detail:  notice,
                effect:  FeedbackEffect::Notice,
            },
            PostToolUseRendering::Feedback {
                summary,
                detail,
                effect,
            } => PostToolUseRendering::Feedback {
                summary,
                detail: format!("{detail}\n{notice}"),
                effect,
            },
        }
    }

    /// State a response that carries no facts in the words the deciding verb chose.
    ///
    /// An unreadable ledger, a rejected reservation selection and an exhausted lock
    /// deadline are three different answers, and [`drift_presentation`] already renders
    /// each one for this event. Reading that presentation keeps them three answers here
    /// instead of collapsing them into a single report that no drift comparison ran.
    /// Only a response with no presentation at all reaches the generic wording, which is
    /// the working-directory answer it was written for.
    fn stated_condition_rendering(&self) -> PostToolUseRendering {
        match &self.presentation {
            EnvelopePresentation::NothingToShow => PostToolUseRendering::NoFeedback,
            EnvelopePresentation::RenderedBlocks { blocks } => {
                let stated_block = blocks.as_slice().first().map_or_else(
                    || {
                        presentation::engine_message_block(
                            UNSTATED_CONDITION_SUMMARY,
                            &self.message,
                        )
                    },
                    Clone::clone,
                );
                PostToolUseRendering::Feedback {
                    summary: stated_block.summary,
                    detail:  stated_block.detail,
                    effect:  FeedbackEffect::Notice,
                }
            },
            EnvelopePresentation::NotProvided => PostToolUseRendering::Feedback {
                summary: UNSTATED_CONDITION_SUMMARY.to_owned(),
                detail:  self.message.clone(),
                effect:  FeedbackEffect::Notice,
            },
        }
    }

    /// Render drift-reported incursions against the reservations of a later reconciliation.
    ///
    /// The rendering also states each other open incident of this worktree that `told_incursions`
    /// does not name: an earlier call can record an incident and then fail to state it. A later
    /// report of that incident can add its commits, and the rendering does not state it again. The
    /// incursions stay undecided when these reservations have no record of one of them.
    pub(crate) fn post_tool_use_rendering_with_live_incursions(
        &self,
        reservations: &RetainedReservationSet,
        told_incursions: &mut ToldIncursions,
    ) -> Result<PostToolUseRendering, UndecidedIncursions> {
        let OutputFacts::Drift(DriftOutcome::Checked(report)) = &self.payload.facts else {
            return Err(UndecidedIncursions);
        };
        let outstanding = tell_reported_incursions(report, reservations, told_incursions)?;
        Ok(
            self.with_maintenance_rendering(self.drift_effects_rendering(
                report,
                IncursionStatements::DecidedBy {
                    reservations,
                    outstanding,
                    told_incursions,
                },
            )),
        )
    }

    /// Render everything a drift response states except its incursions, when the hook cannot read
    /// the current incidents.
    pub(crate) fn post_tool_use_rendering_without_live_incursions(&self) -> PostToolUseRendering {
        let OutputFacts::Drift(DriftOutcome::Checked(report)) = &self.payload.facts else {
            return self.with_maintenance_rendering(PostToolUseRendering::NoFeedback);
        };
        self.with_maintenance_rendering(
            self.drift_effects_rendering(report, IncursionStatements::LeftToNextCall),
        )
    }

    fn drift_effects_rendering(
        &self,
        report: &DriftReport,
        incursion_statements: IncursionStatements<'_>,
    ) -> PostToolUseRendering {
        let mut feedback_lines = FeedbackLines::default();
        append_live_path_attribution_rendering(&report.path_attribution, &mut feedback_lines);
        if let Some(refusal) = scope_acquisition_refusal_line(&report.scope_acquisition) {
            feedback_lines.state(report.scope_acquisition_effect(), refusal);
        }
        for line in unreadable_phase_start_lines(report) {
            feedback_lines.state(FactEffect::Notice, line);
        }
        for result in &report.results {
            let (reservation_id, effects) = match result {
                ReservationDriftResult::Changed {
                    reservation_id,
                    effects,
                } => (reservation_id, effects),
                ReservationDriftResult::Unchanged { .. }
                | ReservationDriftResult::PhaseStartObjectUnknown { .. } => continue,
            };
            for effect in effects.as_slice() {
                match effect {
                    DriftEffect::Incursion { incident_id, .. } => {
                        // Two effects can name one incident with other paths or holders, so the
                        // facts select the line and not the incident id.
                        if let IncursionStatements::DecidedBy {
                            outstanding,
                            told_incursions,
                            ..
                        } = &incursion_statements
                            && outstanding.contains(incident_id)
                            && let Some(incursion) = incursion_facts(*reservation_id, effect)
                            && let Some(line) = told_incursions.line_of(&incursion)
                        {
                            feedback_lines.state(effect.fact_effect(), line.to_owned());
                        }
                    },
                    DriftEffect::Widened { added_scopes } => {
                        feedback_lines.state(
                            effect.fact_effect(),
                            presentation::automatic_widening_line(
                                &reservation_id.to_string(),
                                &scope_paths(added_scopes.as_slice()),
                            ),
                        );
                    },
                    // The removal of an unchanged file needs no action of the session.
                    DriftEffect::Narrowed { .. } => {},
                    DriftEffect::Collision {
                        foreign_reservation_ids,
                        paths,
                    } => feedback_lines.state(
                        effect.fact_effect(),
                        collision_detail(*reservation_id, foreign_reservation_ids, paths),
                    ),
                }
            }
        }
        if let IncursionStatements::DecidedBy {
            reservations,
            told_incursions,
            ..
        } = incursion_statements
        {
            for block in untold_incursion_blocks(report, reservations, told_incursions) {
                feedback_lines.state(FactEffect::Stop(StopCause::Incursion), block);
            }
        }
        let (stop_causes, messages) = feedback_lines.into_causes_and_lines();
        post_tool_use_feedback(stop_causes, &messages, &self.payload.alerts)
    }

    fn post_tool_use_drift_rendering(
        &self,
        report: &DriftReport,
    ) -> Result<PostToolUseRendering, UndecidedIncursions> {
        if report.results.iter().any(|result| {
            result.has_effect(|effect| matches!(effect, DriftEffect::Incursion { .. }))
        }) {
            return Err(UndecidedIncursions);
        }
        let observed_effect = ObservedDriftEffect::from(report.results.as_slice());
        let condition = DriftCondition::observed(&report.path_attribution, observed_effect);
        // `DriftScopeAcquisition::RefusedToSecondRun` requires the run to stop acting in this
        // worktree whatever else was observed, so it always earns a message.
        // The `DriftCondition` arms below that build their own lines never quote `self.message`,
        // so they add `refusal` and each unreadable phase start as its own line.
        let refusal = scope_acquisition_refusal_line(&report.scope_acquisition);
        let refused = refusal.is_some();
        let unquoted_lines = refusal
            .into_iter()
            .chain(unreadable_phase_start_lines(report));
        let messages = match &condition {
            DriftCondition::FirstTouch {
                acquisition,
                scopes,
            } => {
                let mut lines = vec![first_touch_line(acquisition, scopes)];
                lines.extend(unquoted_lines);
                lines
            },
            DriftCondition::Collision => {
                let mut lines = automatic_widening_lines(report);
                lines.extend(collision_details(report));
                lines.extend(unquoted_lines);
                lines
            },
            DriftCondition::Widened => {
                let mut lines = automatic_widening_lines(report);
                lines.extend(unquoted_lines);
                lines
            },
            DriftCondition::Unremarkable if !report.has_hook_effect() && !refused => Vec::new(),
            DriftCondition::UnprotectedIncursion
            | DriftCondition::ProtectedIncursion
            | DriftCondition::AttributionRequired
            | DriftCondition::Unremarkable => {
                vec![format!("{}{}", condition.label(), self.message)]
            },
        };
        Ok(post_tool_use_feedback(
            report.stop_causes_beside_incursion_effects(),
            &messages,
            &self.payload.alerts,
        ))
    }
}

/// The facts of the incursion that `effect` of `reservation_id` reports, or `None` for another
/// effect.
fn incursion_facts(reservation_id: ReservationId, effect: &DriftEffect) -> Option<ToldIncursion> {
    match effect {
        DriftEffect::Incursion {
            incident_id,
            foreign_reservation_ids,
            paths,
            ..
        } => Some(ToldIncursion {
            reservation_id,
            incident_id: *incident_id,
            paths: paths.clone(),
            holders: foreign_reservation_ids.clone(),
        }),
        DriftEffect::Widened { .. }
        | DriftEffect::Narrowed { .. }
        | DriftEffect::Collision { .. } => None,
    }
}

/// Add the line and the facts of each outstanding incursion of `report` to `told_incursions`, in
/// the order of the report. Return the incidents of these incursions.
///
/// The incursions stay undecided when `reservations` has no record of one of these incidents. The
/// facts of the incursions before it then stay in `told_incursions`.
fn tell_reported_incursions(
    report: &DriftReport,
    reservations: &RetainedReservationSet,
    told_incursions: &mut ToldIncursions,
) -> Result<HashSet<IncursionIncidentId>, UndecidedIncursions> {
    let mut outstanding = HashSet::new();
    for result in &report.results {
        let ReservationDriftResult::Changed {
            reservation_id,
            effects,
        } = result
        else {
            continue;
        };
        for effect in effects.as_slice() {
            let DriftEffect::Incursion {
                incident_id,
                commits,
                ..
            } = effect
            else {
                continue;
            };
            let incident = reservations
                .incursion_incidents()
                .find(|incident| incident.id() == *incident_id)
                .ok_or(UndecidedIncursions)?;
            if !matches!(incident.status(), IncursionIncidentStatus::Outstanding) {
                continue;
            }
            let Some(incursion) = incursion_facts(*reservation_id, effect) else {
                continue;
            };
            // A commit of a stated incident is no new fact. `FeedbackLines` gets the told line
            // again, so `HookReader::tell_once` finds `UntoldDetail::NothingNew` in it.
            let line = told_incursions.line_of(&incursion).map_or_else(
                || incursion.line(&render_incursion_commits(commits)),
                str::to_owned,
            );
            told_incursions.insert(line, incursion);
            outstanding.insert(*incident_id);
        }
    }
    Ok(outstanding)
}

/// State each open incident of the worktree of `report` that the report does not name and that the
/// reader was not told.
///
/// After [`MAXIMUM_EARLIER_INCIDENTS`] lines, one more line counts the others. A later answer that
/// states an incursion gives the next lines.
fn untold_incursion_blocks(
    report: &DriftReport,
    reservations: &RetainedReservationSet,
    told_incursions: &mut ToldIncursions,
) -> Vec<String> {
    let mut reported = HashSet::new();
    let mut worktrees = HashSet::new();
    for result in &report.results {
        let ReservationDriftResult::Changed {
            reservation_id,
            effects,
        } = result
        else {
            continue;
        };
        if let Ok(reservation) = reservations.reservation(*reservation_id) {
            worktrees.insert(reservation.actor().worktree);
        }
        reported.extend(effects.as_slice().iter().filter_map(|effect| match effect {
            DriftEffect::Incursion { incident_id, .. } => Some(*incident_id),
            DriftEffect::Widened { .. }
            | DriftEffect::Narrowed { .. }
            | DriftEffect::Collision { .. } => None,
        }));
    }
    let untold = reservations
        .outstanding_incursion_incidents()
        .filter(|incident| {
            !reported.contains(&incident.id())
                && reservations
                    .reservation(incident.reservation_id())
                    .is_ok_and(|entering| worktrees.contains(&entering.actor().worktree))
                && !told_incursions.names_incident(incident.id())
        })
        .collect::<Vec<_>>();
    let mut blocks = Vec::new();
    for incident in untold.iter().take(MAXIMUM_EARLIER_INCIDENTS) {
        let blocked_paths = incident.blocked_paths();
        let incursion = ToldIncursion {
            reservation_id: incident.reservation_id(),
            incident_id:    incident.id(),
            paths:          blocked_paths.paths(),
            holders:        blocked_paths.holders(),
        };
        // The incident has no record of its commits, so the text differs from the line of a report.
        let line = incursion.line(" An earlier check recorded it.");
        told_incursions.insert(line.clone(), incursion);
        blocks.push(line);
    }
    let unstated = untold.len().saturating_sub(MAXIMUM_EARLIER_INCIDENTS);
    if unstated > 0 {
        blocks.push(format!(
            "INCURSION: this worktree has {unstated} more open incidents from earlier checks. STOP. Run `cargo-berth board` to read them."
        ));
    }
    blocks
}

/// Render the stored presentation for a drift response whose feedback the current incursions
/// decide.
///
/// A withheld acquisition gets a block of its own, ahead of everything else. It shares no
/// heading with the widening detail because the two cannot both be true of one summary: a
/// refusal takes and widens nothing by construction, so heading it with the widening summary
/// tells the reader a footprint grew on the invocation that refused to grow it. Front ends
/// publish these blocks and never parse `message`, so the summary is the whole of what the
/// reader is told. It leads because a refusal is a stop, which is the order
/// `post_tool_use_feedback` and the board's own notices already rank in. A collision and an
/// ambiguous attribution are also stops, so their block comes next. An unreadable phase start is a
/// notice, so its block is last.
fn drift_non_incursion_presentation(
    report: &DriftReport,
    alerts: &[Alert],
) -> EnvelopePresentation {
    let mut widening_details = automatic_widening_lines(report);
    let lost_evidence_details = alerts
        .iter()
        .filter(|alert| matches!(alert, Alert::LostIntegrationEvidence(_)))
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let mut blocks = Vec::new();
    if let Some(refusal) = scope_acquisition_refusal_line(&report.scope_acquisition) {
        blocks.push(presentation::engine_message_block(
            SCOPE_ACQUISITION_REFUSED_SUMMARY,
            &refusal,
        ));
    }
    let mut stops = collision_details(report);
    if matches!(
        report.path_attribution,
        DriftPathAttributionOutcome::Ambiguous { .. }
    ) {
        stops.push(attribution_required_line(&drift_path_attribution_message(
            &report.path_attribution,
        )));
    }
    if !stops.is_empty() {
        blocks.push(presentation::engine_message_block(
            IMMEDIATE_STOP_SUMMARY,
            &stops.join("\n"),
        ));
    }
    match (
        widening_details.as_slice(),
        lost_evidence_details.as_slice(),
    ) {
        ([], []) => {},
        (_, [_, ..]) => {
            widening_details.extend(lost_evidence_details);
            blocks.push(presentation::lost_integration_evidence_block(
                &widening_details.join("\n"),
            ));
        },
        ([_, ..], []) => {
            let widening_lines = widening_details.join("\n");
            blocks.push(presentation::engine_message_block(
                &widening_lines,
                &widening_lines,
            ));
        },
    }
    let unreadable_phase_starts = unreadable_phase_start_lines(report);
    if !unreadable_phase_starts.is_empty() {
        let unreadable_lines = unreadable_phase_starts.join("\n");
        blocks.push(presentation::engine_message_block(
            &unreadable_lines,
            &unreadable_lines,
        ));
    }
    rendered_blocks_presentation(blocks)
}

/// Publish every rendered block, or state that the engine found nothing to show.
fn rendered_blocks_presentation(blocks: Vec<RenderedOutputBlock>) -> EnvelopePresentation {
    NonEmptyRenderedBlocks::try_from(blocks).map_or_else(
        |EmptyRenderedBlocks| EnvelopePresentation::nothing_to_show(),
        |blocks| EnvelopePresentation::RenderedBlocks { blocks },
    )
}

/// One line per reservation a drift observation widened, naming the paths it added.
fn automatic_widening_lines(report: &DriftReport) -> Vec<String> {
    report
        .results
        .iter()
        .filter_map(|result| match result {
            ReservationDriftResult::Changed {
                reservation_id,
                effects,
            } => effects.as_slice().iter().find_map(|effect| match effect {
                DriftEffect::Widened { added_scopes } => {
                    Some(presentation::automatic_widening_line(
                        &reservation_id.to_string(),
                        &scope_paths(added_scopes.as_slice()),
                    ))
                },
                DriftEffect::Narrowed { .. }
                | DriftEffect::Incursion { .. }
                | DriftEffect::Collision { .. } => None,
            }),
            ReservationDriftResult::Unchanged { .. }
            | ReservationDriftResult::PhaseStartObjectUnknown { .. } => None,
        })
        .collect()
}

/// One line per reservation whose phase-start commit Git cannot read.
fn unreadable_phase_start_lines(report: &DriftReport) -> Vec<String> {
    report
        .results
        .iter()
        .filter_map(|result| match result {
            ReservationDriftResult::PhaseStartObjectUnknown {
                reservation_id,
                phase_start,
            } => Some(unreadable_phase_start_line(*reservation_id, phase_start)),
            ReservationDriftResult::Unchanged { .. } | ReservationDriftResult::Changed { .. } => {
                None
            },
        })
        .collect()
}

fn unreadable_phase_start_line(reservation_id: ReservationId, phase_start: &GitObjectId) -> String {
    format!(
        "Reservation {reservation_id} could not be compared because git could not read phase-start object {phase_start}. Restore that object before using this drift result."
    )
}

fn collision_details(report: &DriftReport) -> Vec<String> {
    report
        .results
        .iter()
        .filter_map(|result| match result {
            ReservationDriftResult::Changed {
                reservation_id,
                effects,
            } => effects.as_slice().iter().find_map(|effect| match effect {
                DriftEffect::Collision {
                    foreign_reservation_ids,
                    paths,
                } => Some(collision_detail(
                    *reservation_id,
                    foreign_reservation_ids,
                    paths,
                )),
                DriftEffect::Widened { .. }
                | DriftEffect::Narrowed { .. }
                | DriftEffect::Incursion { .. } => None,
            }),
            ReservationDriftResult::Unchanged { .. }
            | ReservationDriftResult::PhaseStartObjectUnknown { .. } => None,
        })
        .collect()
}

fn collision_detail(
    reservation_id: ReservationId,
    foreign_reservation_ids: &ForeignReservationIdSet,
    paths: &CollisionPathSet,
) -> String {
    format!(
        "COLLISION: reservation {reservation_id} could not widen to {} because {} now holds the path. STOP and resolve the overlap before making more changes.",
        paths
            .as_slice()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", "),
        foreign_reservation_ids
            .as_slice()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    )
}

impl OutputPayload {
    const fn from_facts(facts: OutputFacts) -> Self {
        Self {
            facts,
            alerts: Vec::new(),
            checkpoint_ownership: Vec::new(),
            release_reservation_state: None,
        }
    }

    #[cfg(test)]
    const fn pending(command_verb: CommandVerb) -> Self {
        let facts = match command_verb {
            CommandVerb::Board
            | CommandVerb::Init
            | CommandVerb::Check
            | CommandVerb::Claim
            | CommandVerb::Drift
            | CommandVerb::Release
            | CommandVerb::Sequence
            | CommandVerb::Resolve
            | CommandVerb::Renew
            | CommandVerb::Retarget
            | CommandVerb::Identity
            | CommandVerb::Integrate => OutputFacts::NoFacts,
        };
        Self::from_facts(facts)
    }
}

/// Name the configured default answer that recorded a claim's answers.
const fn default_answer_preface(default_answer: DefaultAnswer) -> &'static str {
    match default_answer {
        DefaultAnswer::FirstReady => {
            "The repository's default answer (default_answer = \"first_ready\" in .claude/config/berth.toml) answered this claim."
        },
    }
}

/// The end of an answer's message: the claim that acquires a reservation with every holder.
///
/// The answer itself records no direction. Thus a holder without an earlier recorded order
/// leaves the choice to the caller.
fn acquiring_claim_instruction(
    blockers: &WireOrderedReservationIds,
    recorded_orderings: &RecordedOrderings,
) -> String {
    let holder_orderings = blockers
        .as_slice()
        .iter()
        .map(|id| {
            (
                id,
                SuggestedOrdering::from(recorded_orderings.ordering(*id)),
            )
        })
        .collect::<Vec<_>>();
    let mut instruction = String::new();
    if holder_orderings
        .iter()
        .any(|(_, suggested_ordering)| *suggested_ordering == SuggestedOrdering::Choose)
    {
        let _ = write!(
            instruction,
            " For each `{}`, use `{}` if this work must precede that holder, or `{}` if it must follow.",
            SuggestedOrdering::Choose.argument(),
            SuggestedOrdering::Before.argument(),
            SuggestedOrdering::After.argument(),
        );
    }
    instruction.push_str(" To acquire a reservation, run `cargo-berth claim --head <phase start>");
    for (id, suggested_ordering) in holder_orderings {
        let _ = write!(instruction, " {} {id}", suggested_ordering.argument());
    }
    instruction.push_str(" --overlap-why \"<reason>\" --path <file> ... --json`.");
    instruction
}

fn blocked_message(
    conflicts: &[ReservationConflict],
    approver: Option<&OverlapApprover>,
) -> String {
    let mut message = overlap_holder_description(conflicts);
    match first_touch_disposition_description(conflicts) {
        FirstTouchHolderRecoveryDescription::NotApplicable => {},
        FirstTouchHolderRecoveryDescription::Described(disposition) => {
            message.push(' ');
            message.push_str(&disposition);
        },
    }
    for release in accepted_file_releases(conflicts) {
        message.push(' ');
        message.push_str(&release);
    }
    let _ = write!(
        message,
        " Run `cargo-berth board --json` to inspect the holders.\n\n{}",
        blocked_edit_answer_guidance(conflicts, approver)
    );
    message
}

fn claimed_presentation(
    reservation_id: ReservationId,
    message: &str,
    session_mapping_publication: &SessionIdentityMappingPublication,
) -> EnvelopePresentation {
    let summary = format!("cargo-berth claimed reservation {reservation_id}.");
    let claimed_detail = format!("Reservation id: `{reservation_id}`.\n\n{message}");
    let detail = match session_mapping_publication {
        SessionIdentityMappingPublication::Published
        | SessionIdentityMappingPublication::LeftUnmapped
        | SessionIdentityMappingPublication::ExplicitSelectionAppliesOnlyToCurrentInvocation {
            ..
        } => claimed_detail,
        SessionIdentityMappingPublication::Unavailable { diagnostic } => format!(
            "{claimed_detail}\n\nThe journal append and reservation `{reservation_id}` are durable, but the harness session mapping is unavailable: {diagnostic}. Name reservation `{reservation_id}` explicitly on subsequent commands."
        ),
    };
    presentation::engine_message_block(&summary, &detail).into()
}

/// Notices for automatic releases appended in this invocation, shared by terminal and hook output.
pub(crate) fn automatic_release_notices(settlements: &[ReconciledSettlement]) -> Vec<String> {
    let mut notices = Vec::new();
    for settlement in settlements {
        let reason = match &settlement.disposition {
            ReleaseDisposition::UnchangedScopes(evidence) => format!(
                "no scope path differed against target {}; no owner activity for 24 hours",
                evidence.target_commit(),
            ),
            ReleaseDisposition::RetiredOrphan(reason) => reason.to_string(),
            ReleaseDisposition::Integrated
            | ReleaseDisposition::RewrittenIntegration(_)
            | ReleaseDisposition::Abandoned(_)
            | ReleaseDisposition::KeptOnBranch(_) => continue,
        };
        notices.push(format!(
            "Automatically released reservation {}: {reason}.",
            settlement.reservation_id,
        ));
    }
    notices
}

/// Notices for stale reservations that stay, shared by the headless and the terminal board.
pub(crate) fn stale_unlanded_notices(reservations: &[StaleUnlandedReservation]) -> Vec<String> {
    reservations
        .iter()
        .map(|reservation| {
            let StaleUnlandedReservation {
                reservation_id,
                protection,
                target,
            } = reservation;
            let reason = match protection {
                StaleProtection::Released(tip) => {
                    return format!(
                        "Reservation {reservation_id} had no owner activity for 24 hours, but it stays open. cargo-berth cannot prove that {target} has the work of its protected commit {tip}. When the work is there, run `cargo-berth release {reservation_id}`. {}",
                        unproved_work_exits(*reservation_id)
                    );
                },
                StaleProtection::Committed(path) => {
                    format!(
                        "It is the last reservation that protects committed work that {target} lacks, for example in {}.",
                        path.to_string().escape_debug()
                    )
                },
                StaleProtection::Undecided => {
                    format!("The comparison could not determine whether {target} has the committed work.")
                },
            };
            format!(
                "Reservation {reservation_id} is stale. {reason} To end it and keep the commit, run `cargo-berth release {reservation_id} --keep-work --why deferred` in the holder checkout."
            )
        })
        .collect()
}

/// The occasion an engine response is produced on, for the text that names it.
///
/// A response that says *when* the engine met a condition — `after Bash`, `at
/// SessionStart` — is true only while the harness hook for that event is what invoked
/// the verb. Every verb these events drive is also a verb a person runs by hand, so
/// naming the occasion after the verb would put a harness event in front of a reader no
/// harness event ever reached. The hook process that owns the answer records the
/// occasion instead, once, before the verb runs.
///
/// The occasion also decides which alerts a response carries: [`crate::alert::AlertRouting`]
/// delivers every alert to a verb run by hand, and to a hook only the alerts that concern
/// the invoking worktree.
#[derive(Clone, Copy)]
pub(crate) enum EngineAnswerOccasion {
    /// No harness hook drives this process, so the response names no event.
    DirectInvocation,
    /// A `PostToolUse` hook owns this answer, taken after one Bash call completed.
    CompletedBashCall,
    /// A `SessionStart` hook owns this answer, taken while one session opened.
    OpeningSession,
}

/// The occasion the current process answers on, recorded once by the hook that owns it.
static ENGINE_ANSWER_OCCASION: OnceLock<EngineAnswerOccasion> = OnceLock::new();

impl EngineAnswerOccasion {
    /// Record this occasion for every response the current process goes on to build.
    ///
    /// A process answers exactly one harness event, so the first record stands and a
    /// later one is ignored rather than allowed to re-date an answer already given.
    pub(crate) fn own_this_process(self) { ENGINE_ANSWER_OCCASION.get_or_init(|| self); }

    /// The occasion this process answers on, which is none until a hook records one.
    pub(crate) fn current() -> Self {
        ENGINE_ANSWER_OCCASION
            .get()
            .copied()
            .unwrap_or(Self::DirectInvocation)
    }

    /// Complete one condition clause with the occasion the engine met it on.
    fn summary_for(self, condition: &str) -> String {
        let occasion = match self {
            Self::DirectInvocation => "",
            Self::CompletedBashCall => " after Bash",
            Self::OpeningSession => " at SessionStart",
        };
        format!("{condition}{occasion}.")
    }
}

/// Who a failed ledger read is stated to.
///
/// A verb invoked by hand always states its failure through `message`. What varies is
/// whether a harness hook also puts that sentence in front of someone who was doing
/// something else at the time.
#[derive(Clone, Copy)]
enum LedgerReadFailureAudience {
    /// State the failure everywhere, hook presentations included.
    All,
    /// State it only to a caller that asked, leaving hook presentations silent.
    DirectCallerOnly,
}

/// The engine conditions a harness hook reads, in the words the deciding verb states.
enum HookFacingCondition<'condition> {
    /// This repository is not participating in coordination.
    Unconfigured,
    /// The invocation directory lies under no git worktree this tool could govern.
    OutsideCoordinationDomain,
    /// The reservation ledger could not be read.
    LedgerUnreadable { message: &'condition str },
    /// The bounded ledger-lock deadline was exhausted before the ledger came free.
    Contention { diagnostic: &'condition str },
    /// The request itself could not be accepted.
    InvalidInput { diagnostic: &'condition str },
}

/// Carry a presentation only for the verbs a harness hook reads.
///
/// `check` reaches its user through `hook pre-tool-use`, `board` through
/// `hook session-start`, and `drift` through `hook post-tool-use`, so all three state
/// these conditions in their own words rather than leave a hook to classify a wire
/// status. Every other verb reaches its user through the engine `message`, so naming
/// them here once keeps a new verb from being forgotten in four constructors.
///
/// The verb decides which words a condition gets; it does not decide which occasion
/// those words name. Each of these verbs is shared between its hook and a person
/// running it by hand, so the occasion comes from
/// [`EngineAnswerOccasion::current`] instead.
fn hook_facing_presentation(
    command_verb: CommandVerb,
    condition: &HookFacingCondition<'_>,
) -> EnvelopePresentation {
    match command_verb {
        CommandVerb::Check => pre_tool_use_check_presentation(condition),
        CommandVerb::Board => board_presentation(condition),
        CommandVerb::Drift => drift_presentation(condition),
        CommandVerb::Init
        | CommandVerb::Claim
        | CommandVerb::Release
        | CommandVerb::Sequence
        | CommandVerb::Integrate
        | CommandVerb::Resolve
        | CommandVerb::Renew
        | CommandVerb::Retarget
        | CommandVerb::Identity => EnvelopePresentation::NotProvided,
    }
}

/// State one condition in the words `hook pre-tool-use` publishes about a pending edit.
fn pre_tool_use_check_presentation(condition: &HookFacingCondition<'_>) -> EnvelopePresentation {
    match condition {
        HookFacingCondition::Unconfigured | HookFacingCondition::OutsideCoordinationDomain => {
            EnvelopePresentation::nothing_to_show()
        },
        HookFacingCondition::LedgerUnreadable { message } => {
            presentation::engine_message_block(LEDGER_UNREADABLE_FAIL_OPEN_MESSAGE, message).into()
        },
        HookFacingCondition::Contention { diagnostic } => {
            presentation::engine_message_block(CHECK_CONTENTION_SUMMARY, diagnostic).into()
        },
        HookFacingCondition::InvalidInput { diagnostic } => {
            presentation::engine_message_block(CHECK_REJECTED_REQUEST_SUMMARY, diagnostic).into()
        },
    }
}

/// State one condition in the words a `board` reader is owed, hook or terminal alike.
///
/// A repository outside coordination is not a condition to raise, so an unconfigured
/// board is deliberate silence rather than a notice at every session start. An
/// unreadable ledger and an exhausted lock deadline are both reported, and they are
/// distinguished here so a session-start hook branches on presentation alone: both
/// arrive as the same exit status, and a consumer that had to tell them apart would be
/// classifying a wire status the engine already understands. A rejected request is the
/// caller's own, and a caller reading its own rejection is already reading `message`.
fn board_presentation(condition: &HookFacingCondition<'_>) -> EnvelopePresentation {
    let occasion = EngineAnswerOccasion::current();
    match condition {
        HookFacingCondition::Unconfigured | HookFacingCondition::OutsideCoordinationDomain => {
            EnvelopePresentation::nothing_to_show()
        },
        HookFacingCondition::LedgerUnreadable { message } => presentation::engine_message_block(
            &occasion.summary_for(LEDGER_UNREADABLE_CONDITION),
            &format!("{message} {BOARD_LEDGER_RECOVERY}"),
        )
        .into(),
        HookFacingCondition::Contention { diagnostic } => presentation::engine_message_block(
            &occasion.summary_for(LEDGER_LOCK_DEADLINE_CONDITION),
            &format!(
                "{diagnostic} {} {BOARD_CONTENTION_RECOVERY}",
                spent_retry_budget_sentence(occasion, "the hook did not invoke board again")
            ),
        )
        .into(),
        HookFacingCondition::InvalidInput { .. } => EnvelopePresentation::NotProvided,
    }
}

/// State one condition in the words a `drift` reader is owed, hook or terminal alike.
///
/// The Bash call a `hook post-tool-use` process reports on has already run, so none of
/// these conditions blocks anything; what is at stake is only that the reader learns no
/// drift comparison covered it, and learns which of the three reasons applies. An
/// unconfigured repository is not one of them, so it stays silent.
///
/// An exhausted lock deadline after Bash is silent too. Contention returns before drift
/// publishes a fingerprint, so the cached one stays where the last completed comparison left
/// it and the next Bash call's comparison still covers every change this one saw. A reader
/// told to retry would be retrying a command it never ran.
fn drift_presentation(condition: &HookFacingCondition<'_>) -> EnvelopePresentation {
    let occasion = EngineAnswerOccasion::current();
    match condition {
        HookFacingCondition::Unconfigured | HookFacingCondition::OutsideCoordinationDomain => {
            EnvelopePresentation::nothing_to_show()
        },
        HookFacingCondition::Contention { .. }
            if matches!(occasion, EngineAnswerOccasion::CompletedBashCall) =>
        {
            EnvelopePresentation::nothing_to_show()
        },
        HookFacingCondition::LedgerUnreadable { message } => presentation::engine_message_block(
            &occasion.summary_for(LEDGER_UNREADABLE_CONDITION),
            message,
        )
        .into(),
        HookFacingCondition::Contention { diagnostic } => presentation::engine_message_block(
            &occasion.summary_for(LEDGER_LOCK_DEADLINE_CONDITION),
            &format!(
                "{diagnostic} {}",
                spent_retry_budget_sentence(occasion, "it was not invoked again")
            ),
        )
        .into(),
        HookFacingCondition::InvalidInput { diagnostic } => {
            presentation::engine_message_block(DRIFT_SELECTION_SUMMARY, diagnostic).into()
        },
    }
}

/// State that the bounded ledger-lock wait is already spent, and who did not spend it twice.
///
/// The wait itself is [`MUTATING_VERB_CONTENTION_TOLERANCE`], so the figure is taken from
/// the tolerance the engine actually applies rather than restated beside it. A caller
/// running the verb by hand is free to run it again immediately and is told nothing about
/// a hook that did not.
fn spent_retry_budget_sentence(occasion: EngineAnswerOccasion, unretried: &str) -> String {
    let budget_seconds = MUTATING_VERB_CONTENTION_TOLERANCE.as_secs();
    let spent = format!("The engine already spent its single {budget_seconds}-second retry budget");
    match occasion {
        EngineAnswerOccasion::DirectInvocation => format!("{spent}."),
        EngineAnswerOccasion::CompletedBashCall | EngineAnswerOccasion::OpeningSession => {
            format!("{spent}; {unretried}.")
        },
    }
}

fn engine_result_presentation(summary: &str, detail: &str) -> EnvelopePresentation {
    presentation::engine_message_block(summary, detail).into()
}

fn blocked_claim_refusal_detail(
    conflicts: &[ReservationConflict],
    approver: Option<&OverlapApprover>,
) -> String {
    let mut sections = vec![claim_holder_facts(conflicts)];
    sections.push(blocked_edit_answer_guidance(conflicts, approver));
    append_first_touch_holder_recovery_guidance(&mut sections, conflicts);
    sections.extend(accepted_file_releases(conflicts));
    append_several_holders_guidance(&mut sections, conflicts);
    with_waiting_proofs(sections.join("\n\n"), conflicts)
}

/// Add to `message` the command that gives the proof of each holder whose saved work waits.
///
/// The reconciliation of this claim did not end the holder, so the reader must run that command
/// after the landing.
fn with_waiting_proofs(mut message: String, conflicts: &[ReservationConflict]) -> String {
    for conflict in conflicts {
        match conflict.integration_proof {
            IntegrationProofState::NotNeeded => {},
            IntegrationProofState::Waits => {
                let reservation_id = conflict.reservation_id.to_string();
                let _ = write!(
                    message,
                    "\n\nThe proof of reservation {reservation_id} waits. When the integration target has its work, {}",
                    alert::waiting_proof_step(&reservation_id)
                );
            },
        }
    }
    message
}

fn blocked_edit_refusal_detail(
    requested_scopes: &ReservationScopeSet,
    conflicts: &[ReservationConflict],
    approver: Option<&OverlapApprover>,
) -> String {
    let mut sections = vec![blocked_edit_holder_facts(requested_scopes, conflicts)];
    sections.push(blocked_edit_answer_guidance(conflicts, approver));
    append_first_touch_holder_recovery_guidance(&mut sections, conflicts);
    sections.extend(accepted_file_releases(conflicts));
    append_several_holders_guidance(&mut sections, conflicts);
    sections.join("\n\n")
}

/// For each holder that only accepted a requested file, name the command that frees the file.
fn accepted_file_releases(conflicts: &[ReservationConflict]) -> Vec<String> {
    conflicts
        .iter()
        .filter(|conflict| !conflict.accepted_files.is_empty())
        .map(|conflict| {
            let reservation_id = conflict.reservation_id;
            format!(
                "Reservation {reservation_id} did not reserve these files, but its saved commits changed them: {}. When the integration target has them, run `cargo-berth release {reservation_id}` to free them.",
                joined_paths(&conflict.accepted_files)
            )
        })
        .collect()
}

/// Answers 1-3 name every holder by repeating their flag, answers 1 and 2 mix, and an override
/// binds one holder, so a refusal naming several says how to answer them all.
fn append_several_holders_guidance(sections: &mut Vec<String>, conflicts: &[ReservationConflict]) {
    if conflicts.len() > 1 {
        sections.push(
            "More than one holder remains. Answer every holder in one claim: one `--before` or `--after` per holder, mixed as each holder needs, or one `--defer` per holder; `--override` settles one holder, so it needs the requested scopes narrowed until one holder remains."
                .to_owned(),
        );
    }
}

fn blocked_edit_holder_facts(
    requested_scopes: &ReservationScopeSet,
    conflicts: &[ReservationConflict],
) -> String {
    let holder_lines = conflicts
        .iter()
        .map(|conflict| blocked_edit_holder_line(requested_scopes, conflict))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "The requested edit is blocked for these scopes: {}.\n{holder_lines}",
        render_scopes(requested_scopes),
    )
}

/// One holder of a refused edit: its id, branch and last activity.
///
/// The envelope payload carries every other holder fact. The holder's shared scopes are named
/// only when they differ from the requested scopes the line above already names.
fn blocked_edit_holder_line(
    requested_scopes: &ReservationScopeSet,
    conflict: &ReservationConflict,
) -> String {
    let holder = format!(
        "- Holder `{}` (`{}`): {}",
        conflict.reservation_id,
        conflict.holder_branch(),
        conflict.holder_activity_description(),
    );
    if conflict.overlapping_scopes == *requested_scopes {
        format!("{holder}.")
    } else {
        format!(
            "{holder}; shares {}.",
            render_scopes(&conflict.overlapping_scopes)
        )
    }
}

fn claim_holder_facts(conflicts: &[ReservationConflict]) -> String {
    conflicts
        .iter()
        .map(|conflict| {
            format!(
                "Holder `{}`:\n- coordination run id: `{}`\n- worktree: `{}`\n- branch or detached head: `{}`\n- claimed at: `{}`\n- activity: {}\n- acquisition source: {}\n- reservation purpose: {}\n- exact shared scopes: {}",
                conflict.reservation_id,
                conflict.holder_run_id,
                conflict.holder_worktree_id(),
                conflict.holder_branch(),
                conflict.claimed_at(),
                conflict.holder_activity_description(),
                source_description(&conflict.source),
                purpose_description(&conflict.purpose),
                render_scopes(&conflict.overlapping_scopes),
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The token standing in for a holder id in the answer-command template.
pub(crate) const HOLDER_RESERVATION_ID_PLACEHOLDER: &str = "<holder-reservation-id>";

/// The five answers, each command naming the holder it would answer, and who chooses one.
///
/// A refusal that says it wants an answer "for one named holder" and then prints
/// `<holder-reservation-id>` in every command it offers has named nobody, and the reader cannot
/// run a single line of it. With one holder there is exactly one id those commands could carry,
/// so it is substituted and they run as printed. With several, the placeholder stands: answers 1-3
/// repeat their flag once per holder, answers 1 and 2 mix, and an override names the one holder
/// the reader means.
fn blocked_edit_answer_guidance(
    conflicts: &[ReservationConflict],
    approver: Option<&OverlapApprover>,
) -> String {
    let template = blocked_edit_answer_guidance_template();
    let answers = match conflicts {
        [conflict] => template.replace(
            HOLDER_RESERVATION_ID_PLACEHOLDER,
            &conflict.reservation_id.to_string(),
        ),
        _ => template.to_owned(),
    };
    format!(
        "{answers}\n\n{}\n\nThe trunk-gate bypass is not an edit answer and cannot permit this edit.",
        overlap_answer_chooser(approver)
    )
}

pub(crate) const fn blocked_edit_answer_guidance_template() -> &'static str {
    r#"Answers 1, 2 and 3 name every holder by repeating their flag once per holder, and one claim may mix answers 1 and 2, one flag per holder; answer 4 settles one named holder. Answers 1-4 are `cargo-berth claim` commands run from the repository; each takes the paths and requires a non-empty reason, and records the answer in that one run.

1. Land before the holder. Run `cargo-berth claim --path '<path>' --before <holder-reservation-id> --overlap-why "<reason>"`. The holder waits for the requester to reach trunk.
2. Land after the holder. Run `cargo-berth claim --path '<path>' --after <holder-reservation-id> --overlap-why "<reason>"`. The holder's protected tip must reach trunk and be an ancestor of the requester's `HEAD`.
3. Defer the order. Run `cargo-berth claim --path '<path>' --defer <holder-reservation-id> --overlap-why "<reason>"`. The overlap stays on the board until someone records an order.
4. Override. Run `cargo-berth claim --path '<path>' --override <holder-reservation-id> --overlap-why "<reason>"`. The board keeps the override and its reason.
5. Leave it alone: run no engine command, append nothing, and work elsewhere."#
}

/// Say who chooses the answer: the configured approver's session, or the caller.
///
/// The approver is routing only. The engine records whichever answer a claim carries, so the
/// caller runs the command either way; a configured approver elsewhere only chooses it.
fn overlap_answer_chooser(approver: Option<&OverlapApprover>) -> String {
    match approver {
        None => "No approver is configured, so this session chooses the answer.".to_owned(),
        Some(approver) if approver.caller_is_approver => format!(
            "This worktree is the configured approver, `{}`, so this session chooses the answer.",
            approver.worktree.display()
        ),
        Some(approver) => format!(
            "The configured approver is the session working in `{}`. Send it this overlap: the holder ids, the shared paths, and answers 1-5. Then record the order it chooses by running that answer's claim command from this worktree.",
            approver.worktree.display()
        ),
    }
}

fn first_touch_holder_recovery_guidance(
    conflicts: &[ReservationConflict],
) -> FirstTouchHolderRecoveryDescription {
    let dispositions = conflicts
        .iter()
        .filter(|conflict| matches!(conflict.source, ClaimSource::FirstTouch))
        .map(|conflict| {
            let reservation_id = conflict.reservation_id;
            format!(
                "- Reservation `{reservation_id}`: `cargo-berth release {reservation_id}` once the work is on its integration target, `cargo-berth resolve {reservation_id} --integrated-as <TARGET_OID>` after that release when git cannot prove the integration, or `cargo-berth resolve {reservation_id} --abandon --why <WHY>` when the work was discarded."
            )
        })
        .collect::<Vec<_>>();
    match dispositions.as_slice() {
        [] => FirstTouchHolderRecoveryDescription::NotApplicable,
        [_, ..] => FirstTouchHolderRecoveryDescription::Described(format!(
            "A first-touch holder was acquired by whichever edit reached the paths first, so it may protect no work at all. An overlap answer does not clear one; these commands do, and they belong to the holder:\n\n{}\n\n`release` records the protected checkpoint and must run from the holder's own worktree. Both `resolve` dispositions run from anywhere but assert facts about the holder's work, so ask the holder before recording one.",
            dispositions.join("\n")
        )),
    }
}

fn append_first_touch_holder_recovery_guidance(
    sections: &mut Vec<String>,
    conflicts: &[ReservationConflict],
) {
    match first_touch_holder_recovery_guidance(conflicts) {
        FirstTouchHolderRecoveryDescription::NotApplicable => {},
        FirstTouchHolderRecoveryDescription::Described(guidance) => sections.push(guidance),
    }
}

/// Whether blocked first-touch holders need a disposition description.
enum FirstTouchHolderRecoveryDescription {
    /// None of the blocking reservations came from a first-touch edit.
    NotApplicable,
    /// The description names how each first-touch holder can clear its reservation.
    Described(String),
}

/// Name the verbs that clear a first-touch holder, which no other message reaches.
fn first_touch_disposition_description(
    conflicts: &[ReservationConflict],
) -> FirstTouchHolderRecoveryDescription {
    let first_touch_holders = conflicts
        .iter()
        .filter(|conflict| matches!(conflict.source, ClaimSource::FirstTouch))
        .map(|conflict| conflict.reservation_id.to_string())
        .collect::<Vec<_>>();
    match first_touch_holders.as_slice() {
        [] => FirstTouchHolderRecoveryDescription::NotApplicable,
        [reservation_id] => FirstTouchHolderRecoveryDescription::Described(format!(
            "Reservation {reservation_id} came from a first-touch edit, so its holder clears it with cargo-berth release {reservation_id} once the work is on its integration target, cargo-berth resolve {reservation_id} --integrated-as <TARGET_OID> after that release when git cannot prove the integration, or cargo-berth resolve {reservation_id} --abandon --why <WHY> when the work is discarded."
        )),
        [_, _, ..] => FirstTouchHolderRecoveryDescription::Described(format!(
            "Reservations {} came from first-touch edits, so a holder clears one with cargo-berth release <RESERVATION_ID> once the work is on its integration target, cargo-berth resolve <RESERVATION_ID> --integrated-as <TARGET_OID> after that release when git cannot prove the integration, or cargo-berth resolve <RESERVATION_ID> --abandon --why <WHY> when the work is discarded.",
            first_touch_holders.join(", ")
        )),
    }
}

fn overlap_holder_description(conflicts: &[ReservationConflict]) -> String {
    match conflicts {
        [] => {
            "A foreign reservation overlaps the requested paths; reduce the requested scopes or coordinate with the holder, then retry."
                .to_owned()
        },
        [conflict] => {
            format!(
                "Reservation {} (coordination run {}) on {} ({}, {}) holds paths that overlap the requested paths; reduce the requested scopes or coordinate with the holder, then retry.",
                conflict.reservation_id,
                conflict.holder_run_id,
                conflict.holder_branch(),
                source_description(&conflict.source),
                purpose_description(&conflict.purpose),
            )
        },
        [_, _, ..] => {
            let holder_count = conflicts.len();
            let holders = conflicts
                .iter()
                .map(|conflict| {
                    format!(
                        "reservation {} (coordination run {}) on {} ({}, {})",
                        conflict.reservation_id,
                        conflict.holder_run_id,
                        conflict.holder_branch(),
                        source_description(&conflict.source),
                        purpose_description(&conflict.purpose),
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            format!(
                "{holder_count} reservations hold paths that overlap the requested paths: {holders}; reduce the requested scopes or coordinate with the holders, then retry.",
            )
        },
    }
}

fn checkpoint_release_message(
    reservation_id: ReservationId,
    protected_tip: &ProtectedReservationTip,
    trunk_oid: &GitObjectId,
    pending_files: &PendingFiles,
    session_mapping_publication: &SessionIdentityMappingPublication,
) -> String {
    let checkpoint = format!(
        "Reservation {reservation_id} is outstanding at protected tip {protected_tip}.{} The checkpoint is saved.",
        pending_files.differences(trunk_oid)
    );
    message_with_session_mapping_publication(checkpoint, session_mapping_publication)
}

fn message_with_session_mapping_publication(
    message: String,
    publication: &SessionIdentityMappingPublication,
) -> String {
    match publication {
        SessionIdentityMappingPublication::Published => message,
        SessionIdentityMappingPublication::LeftUnmapped => format!(
            "{message} The command leaves the reservation unmapped for this harness session. A later bare check under this session can open new work."
        ),
        SessionIdentityMappingPublication::ExplicitSelectionAppliesOnlyToCurrentInvocation {
            ..
        } => format!(
            "{message} The explicit reservation selection applies only to this invocation because no usable harness session id was supplied; name the reservation again on a later check."
        ),
        SessionIdentityMappingPublication::Unavailable { diagnostic } => {
            format!("{message} {}", mapping_failure_notice(diagnostic))
        },
    }
}

fn mapping_failure_notice(diagnostic: &str) -> String {
    format!(
        "The harness session mapping could not be published: {diagnostic}. Name the coordination run and reservation explicitly for later drift checks."
    )
}

fn session_mapping_publication_presentation(
    message: &str,
    publication: &SessionIdentityMappingPublication,
) -> EnvelopePresentation {
    match publication {
        SessionIdentityMappingPublication::Published
        | SessionIdentityMappingPublication::LeftUnmapped => {
            EnvelopePresentation::nothing_to_show()
        },
        SessionIdentityMappingPublication::ExplicitSelectionAppliesOnlyToCurrentInvocation {
            ..
        }
        | SessionIdentityMappingPublication::Unavailable { .. } => {
            presentation::degraded_session_mapping_block(message).into()
        },
    }
}

/// The abbreviated object-name length a reader can paste into a git command.
const SHORT_OBJECT_ID_CHARACTERS: usize = 8;

pub(crate) fn short_object_id(commit: &GitObjectId) -> String {
    commit
        .to_string()
        .chars()
        .take(SHORT_OBJECT_ID_CHARACTERS)
        .collect()
}

/// Name the commits behind an incursion's entered paths, or nothing when it has none.
///
/// A path that arrived on a commit and a path just written read identically otherwise,
/// so the reader cannot tell a false incursion from a real one without rebuilding the
/// phase range by hand.
fn render_incursion_commits(commits: &[IncursionCommit]) -> String {
    if commits.is_empty() {
        return String::new();
    }
    let rendered = commits
        .iter()
        .map(|commit| {
            format!(
                "{} \"{}\" ({}) covering {}",
                short_object_id(&commit.commit),
                commit.subject,
                match commit.origin {
                    IncursionCommitOrigin::PhaseAuthored =>
                        "on this phase's own line, not on the first-parent line of a named holder",
                    IncursionCommitOrigin::NotOnTarget => "not on the integration target",
                    IncursionCommitOrigin::AlreadyOnTrunk =>
                        "already on the integration target, so this phase received it",
                    IncursionCommitOrigin::Unknown => "origin undetermined",
                },
                commit
                    .paths
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    format!(" Committed by {rendered}.")
}

/// State what this observation found, and then whether the run that made it may act here.
///
/// The order is deliberate. The incursion is the condition the caller must act on, and the
/// refusal is why nothing was taken for the run that caused it; stating the refusal first
/// would read as a rejection with nothing behind it.
fn drift_message(report: &DriftReport) -> String {
    let mut statements = Vec::new();
    if report.has_reportable_effect() {
        statements.push(drift_effect_message(report));
    }
    if !report.unreserved_files.is_empty() {
        statements.push(format!(
            "Committed changes are in files that no reservation holds: {}.",
            joined_paths(&report.unreserved_files)
        ));
    }
    if let DriftScopeAcquisition::RefusedToSecondRun { rejection } = &report.scope_acquisition {
        statements.push(rejection.to_string());
    }
    if let Some(message) = report.file_judgment.notice() {
        statements.push(message.to_owned());
    }
    if statements.is_empty() {
        return if report.results.is_empty() {
            "No active reservation in this worktree required a drift check.".to_owned()
        } else {
            "The drift check found no new problem and changed no reservation.".to_owned()
        };
    }
    statements.join(" ")
}

fn file_scopes(scopes: &[ReservationScope]) -> String {
    scopes
        .iter()
        .map(|scope| format!("file:{}", scope.path))
        .collect::<Vec<_>>()
        .join(", ")
}

fn drift_effect_message(report: &DriftReport) -> String {
    let mut message = drift_path_attribution_message(&report.path_attribution);
    for result in &report.results {
        let (reservation_id, effects) = match result {
            ReservationDriftResult::Unchanged { .. } => continue,
            ReservationDriftResult::PhaseStartObjectUnknown {
                reservation_id,
                phase_start,
            } => {
                if !message.is_empty() {
                    message.push(' ');
                }
                message.push_str(&unreadable_phase_start_line(*reservation_id, phase_start));
                continue;
            },
            ReservationDriftResult::Changed {
                reservation_id,
                effects,
            } => (reservation_id, effects),
        };
        for effect in effects.as_slice() {
            if !message.is_empty() {
                message.push(' ');
            }
            match effect {
                DriftEffect::Widened { added_scopes } => {
                    let _ = write!(
                        message,
                        "Widened reservation {reservation_id} to cover {}.",
                        file_scopes(added_scopes.as_slice())
                    );
                },
                DriftEffect::Narrowed { removed_scopes } => {
                    let _ = write!(
                        message,
                        "Reservation {reservation_id} no longer holds {}: no change since the start of the work.",
                        file_scopes(removed_scopes.as_slice())
                    );
                },
                DriftEffect::Incursion {
                    incident_id,
                    foreign_reservation_ids,
                    paths,
                    commits,
                } => {
                    let _ = write!(
                        message,
                        "Incursion {incident_id}: reservation {reservation_id} entered {} held by foreign reservation(s) {}.{} Stop and resolve the overlap with `cargo-berth resolve {reservation_id} --incursion {incident_id}` before making more changes. If no coordination run was identified before first-touch attribution, CARGO_BERTH_RUN can select an existing run for later invocations.",
                        paths
                            .as_slice()
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", "),
                        foreign_reservation_ids
                            .as_slice()
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", "),
                        render_incursion_commits(commits)
                    );
                },
                DriftEffect::Collision {
                    foreign_reservation_ids,
                    paths,
                } => {
                    let _ = write!(
                        message,
                        "Reservation {reservation_id} could not widen to {} because foreign reservation(s) {} acquired an edit-blocking overlap. Stop and resolve the collision. Run `cargo-berth board --json` to identify the holders. Run `cargo-berth drift --reservation {reservation_id}` after resolution.",
                        paths
                            .as_slice()
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", "),
                        foreign_reservation_ids
                            .as_slice()
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                },
            }
        }
    }
    message
}

fn append_live_path_attribution_rendering(
    attribution: &DriftPathAttributionOutcome,
    feedback_lines: &mut FeedbackLines,
) {
    match attribution {
        DriftPathAttributionOutcome::FirstTouchReserved {
            acquisition,
            scopes,
        } => feedback_lines.state(
            attribution.fact_effect(),
            first_touch_line(acquisition, scopes),
        ),
        DriftPathAttributionOutcome::IncursionDetected { .. } => {
            feedback_lines.state(
                attribution.fact_effect(),
                format!(
                    "POST-WRITE INCURSION: {}",
                    drift_path_attribution_message(attribution)
                ),
            );
        },
        DriftPathAttributionOutcome::Ambiguous { .. } => {
            feedback_lines.state(
                attribution.fact_effect(),
                attribution_required_line(&drift_path_attribution_message(attribution)),
            );
        },
        DriftPathAttributionOutcome::NotNeeded | DriftPathAttributionOutcome::Attributed { .. } => {
        },
    }
}

/// State that the caller must choose one of several reservations for the changed paths.
fn attribution_required_line(message: &str) -> String {
    format!("{}{message}", DriftCondition::AttributionRequired.label())
}

/// The strongest drift effect an observation's own results carry, ranked as the prefix reports it.
#[derive(Clone, Copy)]
enum ObservedDriftEffect {
    /// At least one result collided with a scope another run holds.
    Collision,
    /// No result collided, and at least one widened the acting run's scopes.
    Widened,
    /// No result did either.
    Neither,
}

impl From<&[ReservationDriftResult]> for ObservedDriftEffect {
    /// A collision outranks a widen, so it is the effect the prefix announces when both appear.
    fn from(results: &[ReservationDriftResult]) -> Self {
        let carries = |wanted: fn(&DriftEffect) -> bool| {
            results.iter().any(|result| result.has_effect(wanted))
        };
        if carries(|effect| matches!(effect, DriftEffect::Collision { .. })) {
            Self::Collision
        } else if carries(|effect| matches!(effect, DriftEffect::Widened { .. })) {
            Self::Widened
        } else {
            Self::Neither
        }
    }
}

/// The condition one drift observation is announced under in `PostToolUse` feedback.
enum DriftCondition<'report> {
    /// Post-write first touch protected the changed paths.
    FirstTouch {
        acquisition: &'report ReservationAcquisition,
        scopes:      &'report ReservationScopeSet,
    },
    /// The write entered foreign reservations and nothing was reserved.
    UnprotectedIncursion,
    /// The write entered foreign reservations and its free paths were reserved.
    ProtectedIncursion,
    /// The changed paths need the caller to choose one of several reservations.
    AttributionRequired,
    /// At least one result collided with a scope another run holds.
    Collision,
    /// The results widened the acting run's reservations.
    Widened,
    /// The observation found none of the above.
    Unremarkable,
}

impl<'report> DriftCondition<'report> {
    /// Classify one observation; a path attribution outranks the results' own effect.
    const fn observed(
        attribution: &'report DriftPathAttributionOutcome,
        effect: ObservedDriftEffect,
    ) -> Self {
        match attribution {
            DriftPathAttributionOutcome::FirstTouchReserved {
                acquisition,
                scopes,
            } => Self::FirstTouch {
                acquisition,
                scopes,
            },
            DriftPathAttributionOutcome::IncursionDetected { protection, .. } => match protection {
                PostWriteFreePathProtection::NotAcquired => Self::UnprotectedIncursion,
                PostWriteFreePathProtection::Acquired { .. } => Self::ProtectedIncursion,
            },
            DriftPathAttributionOutcome::Ambiguous { .. } => Self::AttributionRequired,
            DriftPathAttributionOutcome::NotNeeded
            | DriftPathAttributionOutcome::Attributed { .. } => match effect {
                ObservedDriftEffect::Collision => Self::Collision,
                ObservedDriftEffect::Widened => Self::Widened,
                ObservedDriftEffect::Neither => Self::Unremarkable,
            },
        }
    }

    /// The label before the engine message when no line of its own names the condition. Each line
    /// of `attribution_required_line` also starts with its label.
    const fn label(&self) -> &'static str {
        match self {
            Self::UnprotectedIncursion => "POST-WRITE INCURSION: nothing was reserved. ",
            Self::ProtectedIncursion => "POST-WRITE INCURSION: ",
            Self::AttributionRequired => "DRIFT ATTRIBUTION REQUIRED: ",
            Self::FirstTouch { .. } | Self::Collision | Self::Widened | Self::Unremarkable => "",
        }
    }
}

/// State a withheld scope acquisition as its own stop, wherever drift detail is assembled.
fn scope_acquisition_refusal_line(scope_acquisition: &DriftScopeAcquisition) -> Option<String> {
    match scope_acquisition {
        DriftScopeAcquisition::Permitted => None,
        DriftScopeAcquisition::RefusedToSecondRun { rejection } => {
            Some(format!("SCOPE ACQUISITION REFUSED: {rejection}"))
        },
    }
}

/// Assemble `PostToolUse` feedback from the causes that stop the run, the lines to state, the
/// lines of a stop first, and the protection alerts addressed to this worktree.
///
/// The causes come from the facts of the check, because one line can state more than one of them.
/// An alert is no cause. A stop and lost integration evidence keep their fixed headings. Any other
/// feedback gives the user the session's own lines, with each alert named by `Alert::summary` in
/// place of its recovery line, so each reader is told each fact once.
fn post_tool_use_feedback(
    stop_causes: BTreeSet<StopCause>,
    messages: &[String],
    alerts: &[Alert],
) -> PostToolUseRendering {
    let protection_alerts = alerts
        .iter()
        .filter(|alert| {
            matches!(
                alert,
                Alert::TargetMissing { .. }
                    | Alert::TargetUncovered { .. }
                    | Alert::LostIntegrationEvidence(_)
                    | Alert::MergeExtentUnavailable { .. }
            )
        })
        .collect::<Vec<_>>();
    if messages.is_empty() && protection_alerts.is_empty() {
        return PostToolUseRendering::NoFeedback;
    }
    let lines_with_alerts = |alert_line: fn(&Alert) -> String| {
        messages
            .iter()
            .cloned()
            .chain(protection_alerts.iter().map(|alert| alert_line(alert)))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let detail = lines_with_alerts(ToString::to_string);
    let effect = FeedbackEffect::from(stop_causes);
    let summary = if matches!(effect, FeedbackEffect::Stop(_)) {
        IMMEDIATE_STOP_SUMMARY.to_owned()
    } else if protection_alerts
        .iter()
        .any(|alert| matches!(alert, Alert::LostIntegrationEvidence(_)))
    {
        presentation::lost_integration_evidence_block(&detail).summary
    } else {
        lines_with_alerts(Alert::summary)
    };
    PostToolUseRendering::Feedback {
        summary,
        detail,
        effect,
    }
}

/// State what one post-write first touch did with the changed paths.
fn first_touch_line(acquisition: &ReservationAcquisition, scopes: &ReservationScopeSet) -> String {
    let paths = scopes
        .as_slice()
        .iter()
        .filter(|scope| {
            !acquisition
                .additional_acquisitions
                .iter()
                .any(|extra| extra.scope == **scope)
        })
        .map(|scope| scope.path.to_string())
        .collect::<Vec<_>>();
    let mut line = acquisition_line(acquisition.kind, acquisition.reservation_id, &paths);
    for extra in &acquisition.additional_acquisitions {
        line.push('\n');
        line.push_str(&acquisition_line(
            extra.kind,
            extra.reservation_id,
            &[extra.scope.path.to_string()],
        ));
    }
    line
}

fn acquisition_line(
    kind: ReservationAcquisitionKind,
    reservation_id: ReservationId,
    paths: &[String],
) -> String {
    let reservation_id = reservation_id.to_string();
    match kind {
        ReservationAcquisitionKind::Appended => {
            presentation::first_touch_reservation_line(&reservation_id, paths)
        },
        ReservationAcquisitionKind::Widened => {
            presentation::automatic_widening_line(&reservation_id, paths)
        },
        ReservationAcquisitionKind::Answered => {
            format!("cargo-berth recorded an overlap answer on reservation {reservation_id}")
        },
        ReservationAcquisitionKind::AlreadyHeld => {
            presentation::already_reserved_line(&reservation_id, paths)
        },
    }
}

/// The repository-relative path of each scope, as the `PostToolUse` lines name them.
fn scope_paths(scopes: &[ReservationScope]) -> Vec<String> {
    scopes.iter().map(|scope| scope.path.to_string()).collect()
}

fn drift_path_attribution_message(attribution: &DriftPathAttributionOutcome) -> String {
    match attribution {
        DriftPathAttributionOutcome::NotNeeded | DriftPathAttributionOutcome::Attributed { .. } => {
            String::new()
        },
        DriftPathAttributionOutcome::FirstTouchReserved {
            acquisition,
            scopes,
        } => {
            if acquisition.additional_acquisitions.is_empty() {
                format!(
                    "First-touch reservation {} now protects the changed paths.",
                    acquisition.reservation_id
                )
            } else {
                first_touch_line(acquisition, scopes)
            }
        },
        DriftPathAttributionOutcome::IncursionDetected {
            paths,
            conflicts,
            protection,
        } => {
            let incursion = format!(
                "Post-write detection found changed paths {} inside foreign reservations {}. The write already happened; stop and resolve the incursion before making more changes. Run `cargo-berth board --json` to identify the affected reservations.",
                paths
                    .as_slice()
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", "),
                conflicts
                    .iter()
                    .map(|conflict| conflict.reservation_id.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            match protection {
                PostWriteFreePathProtection::NotAcquired => incursion,
                PostWriteFreePathProtection::Acquired {
                    acquisition,
                    scopes,
                } if !acquisition.additional_acquisitions.is_empty() => {
                    format!("{incursion} {}", first_touch_line(acquisition, scopes))
                },
                PostWriteFreePathProtection::Acquired {
                    acquisition,
                    scopes,
                } => format!(
                    "{incursion} First-touch reservation {} now protects the free paths {}. If no coordination run was identified before this observation, one was started; CARGO_BERTH_RUN can select an existing run for later invocations.",
                    acquisition.reservation_id,
                    scopes
                        .as_slice()
                        .iter()
                        .map(|scope| scope.path.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }
        },
        DriftPathAttributionOutcome::Ambiguous { candidates, paths } => format!(
            "Changed paths {} were not widened because attribution is ambiguous among reservations {}. Run `cargo-berth drift --reservation <id>` with one listed reservation.",
            paths
                .as_slice()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", "),
            candidates
                .as_slice()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn integration_blockers(violations: &[IntegrationViolation]) -> WireOrderedReservationIds {
    WireOrderedReservationIds::sorted_and_deduplicated(
        violations
            .iter()
            .flat_map(|violation| violation.blocking_reservations.iter())
            .map(|reservation| reservation.reservation_id)
            .collect(),
    )
}

/// How an integration refusal names the paths each reservation and hold covers.
#[derive(Clone, Copy)]
enum IntegrationPathListing {
    /// Every path, for a reader who asked to integrate one reservation.
    Listed,
    /// How many scopes, for the trunk gate, which restates its refusal for every entering
    /// reservation of one git command.
    Counted,
}

impl IntegrationPathListing {
    fn render(self, scopes: &ReservationScopeSet) -> String {
        match (self, scopes.as_slice().len()) {
            (Self::Listed, _) => render_scopes(scopes),
            (Self::Counted, 1) => "1 scope".to_owned(),
            (Self::Counted, count) => format!("{count} scopes"),
        }
    }
}

/// The trunk gate's refusal of one entering reservation, with scope counts in place of path lists.
///
/// The envelope payload an `integrate` run returns carries the paths, and so does
/// `cargo-berth board --reservation <id> --json`.
pub(crate) fn trunk_gate_refusal_text(
    target: &IntegrationTarget,
    violation: &IntegrationViolation,
) -> String {
    integration_blocked_message(
        violation.reservation.reservation_id,
        target,
        std::slice::from_ref(violation),
        IntegrationPathListing::Counted,
    )
}

/// The commit that makes a violation of an `EnteringWork::ReplacedTip`.
///
/// The reservation facts name only the current tip, which the proposed update does not hold.
pub(crate) fn replaced_tip_text(violation: &IntegrationViolation) -> Option<String> {
    match &violation.entering_work {
        EnteringWork::Current => None,
        EnteringWork::ReplacedTip(protected_tip) => Some(format!(
            "This update brings commit {protected_tip}, an earlier protected tip of reservation {}. A later tip replaced it, but its integration order still applies.",
            violation.reservation.reservation_id
        )),
    }
}

/// Add one line for each violation that a replaced tip causes.
fn append_replaced_tips(message: &mut String, violations: &[IntegrationViolation]) {
    for replaced_tip in violations.iter().filter_map(replaced_tip_text) {
        message.push('\n');
        message.push_str(&replaced_tip);
    }
}

fn integration_blocked_message(
    reservation_id: ReservationId,
    target: &IntegrationTarget,
    violations: &[IntegrationViolation],
    path_listing: IntegrationPathListing,
) -> String {
    let target_name = target.short_name();
    let mut message = format!(
        "Reservation {reservation_id} cannot enter {target_name} while its integration order is held."
    );
    for violation in violations {
        let _ = write!(
            message,
            "\nEntering reservation {}: {}; purpose: {}; protected paths: {}.",
            violation.reservation.reservation_id,
            source_description(&violation.reservation.source),
            purpose_description(&violation.reservation.purpose),
            path_listing.render(&violation.reservation.scopes),
        );
        append_replaced_tips(&mut message, std::slice::from_ref(violation));
        for blocker in &violation.blocking_reservations {
            let _ = write!(
                message,
                "\nBlocking reservation {}: {}; purpose: {}; protected paths: {}.",
                blocker.reservation_id,
                source_description(&blocker.source),
                purpose_description(&blocker.purpose),
                path_listing.render(&blocker.scopes),
            );
        }
        for hold in &violation.holds {
            message.push('\n');
            message.push_str(&integration_hold_message(
                violation.reservation.reservation_id,
                hold,
                path_listing,
            ));
        }
    }
    let _ = write!(
        message,
        "\nTo deliberately proceed once: cargo-berth integrate {reservation_id} --force --why \"<reason>\". Last resort: CARGO_BERTH_BYPASS=1 <git command>."
    );
    message
}

/// State the action that ends the hold of one ordering edge.
fn ordering_edge_recovery(
    subject: ReservationId,
    predecessor: ReservationId,
    ordering_target: &EdgeOrderingTarget,
    readiness: EdgeReadiness,
) -> String {
    let hold = match readiness {
        EdgeReadiness::Holding { hold } => hold,
        EdgeReadiness::Cancelled | EdgeReadiness::Fulfilled => {
            return "rerun the gate because this edge is no longer holding".to_owned();
        },
    };
    match hold {
        EdgeHold::AwaitingPredecessorCheckpoint => {
            format!("run cargo-berth release {predecessor} after checkpointing it")
        },
        EdgeHold::PredecessorNotOnOrderingTarget { evidence } => {
            unintegrated_predecessor_recovery(subject, predecessor, ordering_target, evidence)
        },
        EdgeHold::AwaitingSuccessorIncorporation => format!(
            "{KEEP_HEAD_STEP} Then rebase this worktree onto current {} so it incorporates the predecessor. Run `cargo-berth integrate {subject}`",
            ordering_target.branch_name()
        ),
    }
}

fn unintegrated_predecessor_recovery(
    subject: ReservationId,
    predecessor: ReservationId,
    ordering_target: &EdgeOrderingTarget,
    evidence: UnintegratedPredecessorEvidence,
) -> String {
    let landing = predecessor_landing_step(predecessor, ordering_target);
    let branch = ordering_target.branch_name();
    match evidence {
        UnintegratedPredecessorEvidence::NotIntegrated => match ordering_target.new_commits_step(
            &format!("reservation {predecessor}"),
            &format!("reservation {subject}"),
        ) {
            Some(step) => format!(
                "{landing} before integrating this reservation. Run `cargo-berth integrate {subject}`. {step}"
            ),
            None => landing,
        },
        UnintegratedPredecessorEvidence::TrunkRewritten => format!(
            "re-record verified evidence with cargo-berth resolve {predecessor} --integrated-as <target-oid>"
        ),
        UnintegratedPredecessorEvidence::PredecessorUnknown => format!(
            "Berth cannot verify reservation {predecessor} against {branch}. Run `cargo-berth release {predecessor}` to read the cause and its repair. After the repair, run `cargo-berth integrate {subject}`"
        ),
        UnintegratedPredecessorEvidence::SuccessorUnknown => format!(
            "Berth cannot compare reservation {predecessor} with the `HEAD` of the worktree that holds reservation {subject}. Make sure that `git log -1` works in that worktree. Then run `cargo-berth integrate {subject}`"
        ),
        UnintegratedPredecessorEvidence::SuccessorWorktreeMissing => format!(
            "Berth finds no worktree that holds reservation {subject}. First, {landing}. Then make a worktree for the branch of reservation {subject}, and run `cargo-berth resolve {subject} --recovered` in it. Then run `cargo-berth integrate {subject}` there"
        ),
        UnintegratedPredecessorEvidence::SuccessorWorktreeUnverified => format!(
            "Git lists a worktree at the recorded folder of reservation {subject}, but Berth cannot verify that it holds the reservation. First, restore access to that folder. Then run `cargo-berth integrate {subject}` in it. If a different worktree uses that folder, {landing}. Then run `cargo-berth resolve {subject} --recovered` in a worktree for the branch of reservation {subject}"
        ),
        UnintegratedPredecessorEvidence::ComparisonFailed => format!(
            "Git could not compare reservation {predecessor} with the work of reservation {subject}. Run `cargo-berth integrate {subject}` again. If the comparison fails again, {landing}"
        ),
        UnintegratedPredecessorEvidence::TargetUnknown => format!(
            "Berth cannot read branch {branch}, which orders these reservations. Run `git log -1 refs/heads/{branch}` to read the cause. Repair that branch, then run `cargo-berth integrate {subject}`"
        ),
    }
}

/// State how the predecessor reaches the branch that orders its edge.
fn predecessor_landing_step(
    predecessor: ReservationId,
    ordering_target: &EdgeOrderingTarget,
) -> String {
    match ordering_target {
        EdgeOrderingTarget::CrossTarget {
            predecessor: branch,
            trunk,
        } => format!("land {} on {}", branch.short_name(), trunk.short_name()),
        EdgeOrderingTarget::RepositoryTrunk(_) => {
            format!("run cargo-berth integrate {predecessor}")
        },
        EdgeOrderingTarget::SharedTarget(target) => format!(
            "integrate reservation {predecessor} into {}. In its worktree, run `cargo-berth integrate {predecessor}`",
            target.short_name()
        ),
        EdgeOrderingTarget::Unreadable(_) | EdgeOrderingTarget::Unavailable => format!(
            "check the missing ordering target with `cargo-berth board --reservation {predecessor} --json`"
        ),
    }
}

fn integration_hold_message(
    subject: ReservationId,
    hold: &IntegrationHold,
    path_listing: IntegrationPathListing,
) -> String {
    match hold {
        IntegrationHold::OrderingEdge {
            edge_id,
            predecessor,
            ordering_target,
            scopes,
            reason,
            readiness,
            ..
        } => {
            let recovery =
                ordering_edge_recovery(subject, *predecessor, ordering_target, *readiness);
            format!(
                "Ordering edge {edge_id} waits on reservation {predecessor}; covered paths: {}; recorded reason: {reason}; recovery: {recovery}.",
                path_listing.render(scopes),
            )
        },
        IntegrationHold::DeferredOverlap {
            deferred,
            blocker,
            scopes,
            reason,
            ..
        } => {
            let counterpart = if *deferred == subject {
                *blocker
            } else {
                *deferred
            };
            format!(
                "Unresolved deferral with reservation {counterpart}; covered paths: {}; recorded reason: {reason}; recovery: cargo-berth {}.",
                path_listing.render(scopes),
                answer::unordered_sequence_instruction(
                    counterpart,
                    subject,
                    &format!("\"{}\"", shell_double_quoted(&reason.to_string())),
                ),
            )
        },
    }
}

fn render_scopes(scopes: &ReservationScopeSet) -> String {
    scopes
        .as_slice()
        .iter()
        .map(|scope| {
            let kind = match scope.kind {
                ScopeKind::File => "file",
                ScopeKind::Tree => "tree",
            };
            format!("{kind}:{}", scope.path)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn shell_double_quoted(value: &str) -> String { value.replace('\\', "\\\\").replace('"', "\\\"") }

fn source_description(claim_source: &ClaimSource) -> String {
    match claim_source {
        ClaimSource::WorkPlan { plan, phase } => format!("plan {plan}, phase {phase}"),
        ClaimSource::FirstTouch => "first-touch edit".to_owned(),
        ClaimSource::PlanShrink => "plan shrink".to_owned(),
        ClaimSource::Explicit => "explicit claim".to_owned(),
        ClaimSource::Enrolled => "enrolled worktree changes".to_owned(),
        ClaimSource::Cover { covered_branch } => {
            format!("cover for {}", covered_branch.short_name())
        },
    }
}

fn purpose_description(reservation_purpose: &ReservationPurpose) -> String {
    match reservation_purpose {
        ReservationPurpose::Explained(explanation) => explanation.to_string(),
        ReservationPurpose::NotProvidedByCaller => "no reason provided by caller".to_owned(),
    }
}

impl From<InitializationState> for InitializationResource {
    fn from(initialization_state: InitializationState) -> Self {
        match initialization_state {
            InitializationState::Created => Self::Created,
            InitializationState::Existing => Self::Existing,
        }
    }
}

impl From<&ManagedHookInstallation> for InitializedManagedHook {
    fn from(installation: &ManagedHookInstallation) -> Self {
        Self {
            name:       installation.name().to_owned(),
            activation: ManagedHookActivation::from(installation.activation()),
        }
    }
}

impl From<&ManagedHookActivationOutcome> for ManagedHookActivation {
    fn from(activation: &ManagedHookActivationOutcome) -> Self {
        match activation {
            ManagedHookActivationOutcome::Active { installation } => Self::Active {
                installation: ActiveHookInstallation::from(*installation),
            },
            ManagedHookActivationOutcome::Inactive { reason } => Self::Inactive {
                reason: ManagedHookInactivity::from(reason),
            },
        }
    }
}

impl From<ActiveManagedHookInstallation> for ActiveHookInstallation {
    fn from(installation: ActiveManagedHookInstallation) -> Self {
        match installation {
            ActiveManagedHookInstallation::Installed => Self::Installed,
            ActiveManagedHookInstallation::Current => Self::Current,
        }
    }
}

impl From<&crate::gate::install::ManagedHookInactivity> for ManagedHookInactivity {
    fn from(reason: &crate::gate::install::ManagedHookInactivity) -> Self {
        match reason {
            crate::gate::install::ManagedHookInactivity::PreservedUnmanaged => {
                Self::PreservedUnmanaged
            },
            crate::gate::install::ManagedHookInactivity::InstallationFailed { diagnostic } => {
                Self::InstallationFailed {
                    diagnostic: diagnostic.clone(),
                }
            },
        }
    }
}

fn initialization_message(
    hooks: &[InitializedManagedHook],
    enrollment: &WorktreeEnrollmentReport,
) -> String {
    let mut message = INITIALIZED_MESSAGE.to_owned();
    for hook in hooks {
        match &hook.activation {
            ManagedHookActivation::Active { .. } => {},
            ManagedHookActivation::Inactive {
                reason: ManagedHookInactivity::PreservedUnmanaged,
            } => {
                let _ = write!(
                    message,
                    " Hook '{}' is occupied by an unmanaged hook, so cargo-berth protection for that hook is not active. Incorporate the existing hook in a wrapper or move it aside, then rerun cargo berth init.",
                    hook.name
                );
            },
            ManagedHookActivation::Inactive {
                reason: ManagedHookInactivity::InstallationFailed { diagnostic },
            } => {
                let _ = write!(
                    message,
                    " Hook '{}' is not active because cargo-berth could not install it: {diagnostic}. Resolve the reported hook installation error, then rerun cargo berth init.",
                    hook.name
                );
            },
        }
    }
    append_enrollment_message(&mut message, enrollment);
    message
}

fn append_enrollment_message(message: &mut String, enrollment: &WorktreeEnrollmentReport) {
    for worktree in &enrollment.enrolled {
        let _ = write!(
            message,
            "\nEnrolled reservation {}: {} ({}).",
            worktree.reservation_id,
            worktree.worktree_root.display(),
            worktree.branch,
        );
    }
    for overlap in &enrollment.overlaps {
        let _ = write!(
            message,
            "\nEnrollment overlap between {} and {}: {}.\nChoose an integration order:",
            overlap.first_reservation_id,
            overlap.second_reservation_id,
            render_scopes(&overlap.shared_scopes),
        );
        for command in &overlap.sequence_commands {
            let _ = write!(message, "\n  {command}");
        }
    }
    for failure in &enrollment.failures {
        let _ = write!(
            message,
            "\nEnrollment failed for {} ({}): {}",
            failure.worktree_root.display(),
            failure.reason.as_str(),
            failure.diagnostic,
        );
    }
}

/// Check the `exit_code` and the `payload.reservation_state` of a `release` response. Only
/// [`BerthExit::ReservationUnjudged`] has a `payload.cause`.
#[cfg(test)]
#[track_caller]
pub(crate) fn assert_release_answer(
    output_envelope: &OutputEnvelope,
    exit_code: BerthExit,
    reservation_state: &str,
) -> Result<(), Error> {
    let envelope = serde_json::to_value(output_envelope)?;
    assert_eq!(envelope["exit_code"], u8::from(exit_code), "{envelope}");
    assert_eq!(
        envelope["payload"]["reservation_state"], reservation_state,
        "{envelope}"
    );
    assert_eq!(
        envelope["payload"].get("cause").is_some(),
        exit_code == BerthExit::ReservationUnjudged,
        "{envelope}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::error::Error as StandardError;
    use std::path::Path;
    use std::path::PathBuf;

    use serde_json::Error;
    use serde_json::Value;
    use serde_json::json;

    use super::Alert;
    use super::CheckpointDetail;
    use super::CommandVerb;
    use super::CoordinationRunMarkerRetirement;
    use super::CoverCause;
    use super::DeferredMaintenance;
    use super::DriftCheckEnd;
    use super::FeedbackEffect;
    use super::IntegrationEvidenceStatus;
    use super::JudgedBranch;
    use super::LEDGER_UNREADABLE_FAIL_OPEN_MESSAGE;
    use super::OpenReservationReason;
    use super::OutputEnvelope;
    use super::OutputStatus;
    use super::PendingFiles;
    use super::PostCommitRendering;
    use super::PostToolUseRendering;
    use super::ReconciledSettlement;
    use super::ReleaseDiagnostic;
    use super::ReleaseDisposition;
    use super::ReleaseNextStep;
    use super::ReleasePassNotices;
    use super::ReleaseReservationState;
    use super::ReservationAcquisition;
    use super::RetainedReservationSet;
    use super::RetentionMaintenance;
    use super::SequenceRejectionKind;
    use super::SessionIdentityMappingPublication;
    use super::StopCause;
    use super::ToldIncursions;
    use super::UncoveredComparison;
    use super::UndecidedIncursions;
    use super::UnlandedAcceptedFiles;
    use super::assert_release_answer;
    use super::untold_incursion_blocks;
    use crate::config::ConfigError;
    use crate::config::InitializationState;
    use crate::constants::IMMEDIATE_STOP_SUMMARY;
    use crate::constants::MAXIMUM_EARLIER_INCIDENTS;
    use crate::constants::SAVED_WORK_SYSTEM_MESSAGE;
    use crate::drift::test_support;
    use crate::edge::EdgeHold;
    use crate::edge::EdgeOrderingTarget;
    use crate::edge::EdgeReadiness;
    use crate::edge::IntegrationHold;
    use crate::edge::OrderingReason;
    use crate::edge::UnintegratedPredecessorEvidence;
    use crate::exit::BerthExit;
    use crate::ids::CoordinationRunId;
    use crate::ids::EdgeId;
    use crate::ids::EventId;
    use crate::ids::RepoInstanceId;
    use crate::ids::ReservationId;
    use crate::ids::ReservationScopePath;
    use crate::ids::WorktreeId;
    use crate::ledger::IncursionIncidentId;
    use crate::ledger::IntegrationTarget;
    use crate::ledger::JournalEvent;
    use crate::ledger::JournalOperation;
    use crate::ledger::LedgerError;
    use crate::ledger::LedgerInitialization;
    use crate::ledger::LedgerTransactionError;
    use crate::ledger::ReservationScope;
    use crate::ledger::ReservationScopeSet;
    use crate::ledger::ScopeKind;
    use crate::presentation::EnvelopePresentation;
    use crate::reservation::LifecycleTransitionError;
    use crate::reservation::ReservationReplayError;

    const CLAIM_HEAD: &str = "1111111111111111111111111111111111111111";
    const REPLAY_RESERVATION_ID: &str = "01991f4d-77d8-7f5f-9a1f-000000000001";

    fn assert_recovery(output: &OutputEnvelope, expected: &str) -> Result<(), Error> {
        assert_eq!(output.render_text(), expected);
        assert_eq!(serde_json::to_value(output)?["message"], expected);
        Ok(())
    }

    fn checked_drift(results: &Value) -> Result<OutputEnvelope, Error> {
        let report = test_support::permitted_report(&json!({"status": "not_needed"}), results)?;
        Ok(test_support::drift_envelope(report))
    }

    /// A checked drift response with `results` that states one release of each of two
    /// reconciliations.
    fn drift_after_two_releases(
        results: &Value,
    ) -> Result<(OutputEnvelope, [ReservationId; 2]), Box<dyn std::error::Error>> {
        let released = [ReservationId::new(), ReservationId::new()];
        let mut output = checked_drift(results)?;
        for reservation_id in released {
            output = output.with_automatic_releases(&[ReconciledSettlement {
                reservation_id,
                disposition: ReleaseDisposition::RetiredOrphan("worktree gone".parse()?),
            }]);
        }
        Ok((output, released))
    }

    fn assert_states_each_release(
        rendering: PostToolUseRendering,
        released: [ReservationId; 2],
    ) -> Result<(), Box<dyn std::error::Error>> {
        let PostToolUseRendering::Feedback { detail, .. } = rendering else {
            return Err("the hook should state the releases".into());
        };
        for reservation_id in released {
            let notice = format!("Automatically released reservation {reservation_id}:");
            assert_eq!(detail.matches(&notice).count(), 1, "{detail}");
        }
        Ok(())
    }

    /// The session has nothing to do about a file that left its reservation without work.
    #[test]
    fn a_hook_is_quiet_when_drift_only_removes_unchanged_files()
    -> Result<(), Box<dyn std::error::Error>> {
        let id = ReservationId::new();
        let output = checked_drift(&json!([narrowed(id)]))?;

        assert!(matches!(
            output.post_tool_use_rendering(),
            Ok(PostToolUseRendering::NoFeedback)
        ));
        assert!(matches!(
            output.post_tool_use_rendering_without_live_incursions(),
            PostToolUseRendering::NoFeedback
        ));
        let envelope = serde_json::to_value(&output)?;
        assert_eq!(envelope["status"], "clear");
        assert_eq!(
            envelope["message"],
            format!(
                "Reservation {id} no longer holds file:src/lib.rs: no change since the start of the work."
            )
        );
        Ok(())
    }

    #[test]
    fn live_incursions_keep_the_releases_of_both_reconciliations()
    -> Result<(), Box<dyn std::error::Error>> {
        let (output, released) = drift_after_two_releases(&json!([]))?;

        let rendering = output
            .post_tool_use_rendering_with_live_incursions(
                &RetainedReservationSet::default(),
                &mut ToldIncursions::default(),
            )
            .map_err(|UndecidedIncursions| "the hook should decide the incursions")?;
        assert_states_each_release(rendering, released)
    }

    /// The hook then states only what drift recorded, and no later call finds the releases again.
    #[test]
    fn an_absent_incident_keeps_the_releases_of_both_reconciliations()
    -> Result<(), Box<dyn std::error::Error>> {
        let (output, released) = drift_after_two_releases(&json!([incursion(
            ReservationId::new(),
            &[IncursionIncidentId::new()]
        )]))?;

        assert!(matches!(
            output.post_tool_use_rendering_with_live_incursions(
                &RetainedReservationSet::default(),
                &mut ToldIncursions::default(),
            ),
            Err(UndecidedIncursions)
        ));
        assert_states_each_release(
            output.post_tool_use_rendering_without_live_incursions(),
            released,
        )
    }

    /// The hook keeps the facts of the lines that the reader already has. Thus the next call does
    /// not state such an incident again.
    #[test]
    fn an_absent_incident_keeps_the_facts_of_the_incidents_before_it()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = ReservationId::new();
        let [present, absent] = [(); 2].map(|()| IncursionIncidentId::new());
        let (output, _) =
            drift_after_two_releases(&json!([incursion(reservation_id, &[present, absent])]))?;
        let mut told_incursions = ToldIncursions::default();

        let rendering = output.post_tool_use_rendering_with_live_incursions(
            &reservations_with_open_incidents(reservation_id, &[present])?,
            &mut told_incursions,
        );

        assert!(matches!(rendering, Err(UndecidedIncursions)));
        assert!(told_incursions.names_incident(present));
        assert!(!told_incursions.names_incident(absent));
        Ok(())
    }

    /// The retained state after `reservation_id` recorded the open incidents `incident_ids`.
    fn reservations_with_open_incidents(
        reservation_id: ReservationId,
        incident_ids: &[IncursionIncidentId],
    ) -> Result<RetainedReservationSet, Box<dyn std::error::Error>> {
        let claim = serde_json::from_value::<JournalEvent>(json!({
            "schema_version": 2,
            "event_id": EventId::new(),
            "actor": {
                "repository": RepoInstanceId::new(),
                "worktree": WorktreeId::new(),
                "run": CoordinationRunId::new(),
            },
            "at": "2026-12-24T00:00:00.000Z",
            "projection_generation": 1,
            "op": "claim",
            "reservation_id": reservation_id,
            "scopes": [{"path": "src", "kind": "tree"}],
            "source": {"kind": "explicit"},
            "purpose": {"kind": "not_provided_by_caller"},
            "trunk_at_claim": CLAIM_HEAD,
            "head_snapshot": {
                "kind": "branch",
                "full_ref": "refs/heads/phase",
                "head": CLAIM_HEAD,
            },
            "phase_start_head": CLAIM_HEAD,
            "worktree_root": "/repo",
            "worktree_administrative_locator": ".",
            "authorization": {"kind": "no_conflict"},
            "coordination_identity_provenance": "presented",
        }))?;
        let holder = ReservationId::new();
        let incursions = incident_ids
            .iter()
            .map(|incident_id| {
                serde_json::from_value(json!({
                    "op": "incursion",
                    "incident_id": incident_id,
                    "reservation_id": reservation_id,
                    "blocked_paths": [{"path": "foreign.rs", "holders": [holder]}],
                }))
            })
            .collect::<Result<Vec<JournalOperation>, Error>>()?;
        Ok(RetainedReservationSet::replay(&[claim])?.with_pending_incursions(&incursions)?)
    }

    #[test]
    fn earlier_incidents_above_the_limit_get_one_line_with_their_count()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = ReservationId::new();
        let report = test_support::permitted_report(
            &json!({"status": "not_needed"}),
            &json!([narrowed(reservation_id)]),
        )?;
        let incident_ids = [(); MAXIMUM_EARLIER_INCIDENTS + 1].map(|()| IncursionIncidentId::new());
        let stated_ids = &incident_ids[..MAXIMUM_EARLIER_INCIDENTS];
        let assert_states_each_incident = |blocks: &[String]| {
            assert_eq!(blocks.len(), stated_ids.len(), "{blocks:?}");
            for (block, incident_id) in blocks.iter().zip(stated_ids) {
                assert!(
                    block.contains(&format!("incident {incident_id}.")),
                    "{block}"
                );
            }
        };

        let at_limit = untold_incursion_blocks(
            &report,
            &reservations_with_open_incidents(reservation_id, stated_ids)?,
            &mut ToldIncursions::default(),
        );
        let above_limit = untold_incursion_blocks(
            &report,
            &reservations_with_open_incidents(reservation_id, &incident_ids)?,
            &mut ToldIncursions::default(),
        );

        assert_states_each_incident(&at_limit);
        let (others, stated) = above_limit
            .split_last()
            .ok_or("the answer should state the incidents")?;
        assert_states_each_incident(stated);
        // The literal value fixes the documented limit of 5 earlier incidents on purpose.
        assert_eq!(stated.len(), 5, "{stated:?}");
        assert!(others.contains("has 1 more open incidents"), "{others}");
        Ok(())
    }

    /// The result of a reservation that recorded one incursion for each of `incident_ids`.
    fn incursion(reservation_id: ReservationId, incident_ids: &[IncursionIncidentId]) -> Value {
        let effects = incident_ids
            .iter()
            .map(|incident_id| {
                json!({
                    "kind": "incursion",
                    "incident_id": incident_id,
                    "foreign_reservation_ids": [ReservationId::new()],
                    "paths": ["path-0.rs"],
                    "commits": []
                })
            })
            .collect::<Vec<_>>();
        test_support::changed(reservation_id, &effects)
    }

    /// The result of a reservation that lost a file without work.
    fn narrowed(reservation_id: ReservationId) -> Value {
        test_support::changed(
            reservation_id,
            &[json!({
                "kind": "narrowed",
                "removed_scopes": [{"path": "src/lib.rs", "kind": "file"}]
            })],
        )
    }

    fn first_touch() -> Value {
        json!({
            "status": "first_touch_claimed",
            "acquisition": {
                "kind": "appended",
                "reservation_id": ReservationId::new(),
                "target": {
                    "ref": "refs/heads/main",
                    "short_name": "main",
                    "source": "repository_trunk",
                    "commit": "2".repeat(40)
                },
                "coordination_run_id": CoordinationRunId::new(),
                "phase_start_head": "2".repeat(40),
                "marker_publication": {"status": "published"},
                "session_mapping_publication": {"status": "published"}
            },
            "scopes": [{"path": "src/lib.rs", "kind": "file"}]
        })
    }

    #[test]
    fn a_file_warning_sets_the_bash_heading_after_a_failed_comparison()
    -> Result<(), Box<dyn StandardError>> {
        let warning = |target: &str, comparison| -> Result<Alert, Box<dyn StandardError>> {
            Ok(Alert::UncoveredWork {
                reservation_id: ReservationId::new(),
                worktree: "/holder".parse()?,
                target: IntegrationTarget::from_branch_argument(target)?,
                trunk: IntegrationTarget::from_branch_argument("main")?,
                comparison,
            })
        };
        let failed = warning(
            "release",
            UncoveredComparison::Failed {
                scopes: Vec::new(),
                error:  "missing upstream".to_owned(),
            },
        )?;
        let changed = warning(
            "integration",
            UncoveredComparison::Changed {
                files: vec!["src/lib.rs".parse()?],
            },
        )?;
        let answer = checked_drift(&json!([]))?.with_caller_alerts(vec![failed, changed]);
        assert_eq!(
            answer.caller_alert_heading("cargo-berth found work in another worktree."),
            SAVED_WORK_SYSTEM_MESSAGE
        );
        Ok(())
    }

    #[test]
    fn an_edit_keeps_the_summary_after_a_transfer() -> Result<(), Box<dyn StandardError>> {
        let local_hold = ReservationId::new();
        let foreign = ReservationId::new();
        let touch = first_touch();
        let mut acquisition: ReservationAcquisition =
            serde_json::from_value(touch["acquisition"].clone())?;
        acquisition.transferred_holds = Box::new([local_hold]);
        let scopes = serde_json::from_value(touch["scopes"].clone())?;
        let alert = Alert::UncoveredWork {
            reservation_id: foreign,
            worktree:       "/holder".parse()?,
            target:         IntegrationTarget::from_branch_argument("integration")?,
            trunk:          IntegrationTarget::from_branch_argument("main")?,
            comparison:     UncoveredComparison::Changed {
                files: vec!["src/lib.rs".parse()?],
            },
        };
        let warning = alert.to_string();
        let answer = OutputEnvelope::clear_check(scopes, acquisition, None)
            .with_caller_alerts(vec![alert])
            .with_alerts(Vec::new());
        assert_eq!(answer.caller_alert_text(), Some(warning));
        let envelope = serde_json::to_value(&answer)?;
        let block = &envelope["presentation"]["blocks"][0];
        assert_eq!(block["summary"], SAVED_WORK_SYSTEM_MESSAGE);
        assert!(
            block["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("integration")),
            "{block}"
        );
        assert_eq!(
            answer.edit_system_message(&answer.rendered_blocks()),
            SAVED_WORK_SYSTEM_MESSAGE
        );
        Ok(())
    }

    /// The detail and the effect that the hook states.
    fn stated(
        rendering: Result<PostToolUseRendering, UndecidedIncursions>,
    ) -> Result<(String, FeedbackEffect), Box<dyn std::error::Error>> {
        match rendering {
            Ok(PostToolUseRendering::Feedback { detail, effect, .. }) => Ok((detail, effect)),
            Ok(PostToolUseRendering::NoFeedback) => Err("the hook should state feedback".into()),
            Err(UndecidedIncursions) => Err("the hook should decide the incursions".into()),
        }
    }

    /// The line has the words of a report that holds only the unreadable phase start.
    #[test]
    fn an_unreadable_phase_start_is_stated_beside_an_incursion()
    -> Result<(), Box<dyn std::error::Error>> {
        let entering = ReservationId::new();
        let incident_id = IncursionIncidentId::new();
        let unreadable = test_support::unreadable_phase_start(ReservationId::new());
        let entered = incursion(entering, &[incident_id]);
        let expected = checked_drift(&json!([unreadable]))?.message;
        let reservations = reservations_with_open_incidents(entering, &[incident_id])?;

        for results in [json!([unreadable, entered]), json!([entered, unreadable])] {
            let output = checked_drift(&results)?;
            let mut told_incursions = ToldIncursions::default();

            assert_eq!(
                stated(Ok(output.post_tool_use_rendering_without_live_incursions()))?,
                (expected.clone(), FeedbackEffect::Notice)
            );

            let (detail, effect) = stated(output.post_tool_use_rendering_with_live_incursions(
                &reservations,
                &mut told_incursions,
            ))?;
            assert_eq!(effect, FeedbackEffect::stop(StopCause::Incursion));
            assert!(detail.starts_with("INCURSION: reservation"), "{detail}");
            assert_eq!(detail.matches(&expected).count(), 1, "{detail}");
            assert!(told_incursions.names_incident(incident_id));
        }
        Ok(())
    }

    /// The hook states the line one time, also when it quotes the message that has the line.
    #[test]
    fn an_unreadable_phase_start_is_stated_once_without_an_incursion()
    -> Result<(), Box<dyn std::error::Error>> {
        let not_needed = json!({"status": "not_needed"});
        let unreadable = test_support::unreadable_phase_start(ReservationId::new());
        let expected = checked_drift(&json!([unreadable]))?.message;

        for (condition, path_attribution, other_results, expected_effect) in [
            (
                "a first touch",
                first_touch(),
                Vec::new(),
                FeedbackEffect::Notice,
            ),
            (
                "a collision",
                not_needed.clone(),
                vec![test_support::collision(
                    ReservationId::new(),
                    ReservationId::new(),
                )],
                FeedbackEffect::stop(StopCause::ScopeOverlap),
            ),
            (
                "a widening",
                not_needed.clone(),
                vec![test_support::widening(ReservationId::new())],
                FeedbackEffect::Notice,
            ),
            (
                "an ambiguous attribution",
                test_support::ambiguous_attribution([ReservationId::new(), ReservationId::new()]),
                Vec::new(),
                FeedbackEffect::stop(StopCause::AttributionRequired),
            ),
            (
                "no other result",
                not_needed,
                Vec::new(),
                FeedbackEffect::Notice,
            ),
        ] {
            let mut results = other_results;
            results.push(unreadable.clone());
            let report = test_support::permitted_report(&path_attribution, &Value::Array(results))?;
            let output = test_support::drift_envelope(report);

            let (detail, effect) = stated(output.post_tool_use_rendering())?;

            assert_eq!(effect, expected_effect, "{condition}");
            assert_eq!(
                detail.matches(&expected).count(),
                1,
                "{condition}: {detail}"
            );
        }
        Ok(())
    }

    /// A front end reads the blocks and not the message.
    #[test]
    fn the_presentation_beside_an_incursion_has_collisions_and_unreadable_phase_starts()
    -> Result<(), Box<dyn std::error::Error>> {
        let entered = incursion(ReservationId::new(), &[IncursionIncidentId::new()]);
        let collided = test_support::collision(ReservationId::new(), ReservationId::new());
        let unreadable = test_support::unreadable_phase_start(ReservationId::new());
        let (collision_line, _) =
            stated(checked_drift(&json!([collided]))?.post_tool_use_rendering())?;
        let unreadable_line = checked_drift(&json!([unreadable]))?.message;

        let envelope =
            serde_json::to_value(checked_drift(&json!([entered, collided, unreadable]))?)?;

        assert_eq!(
            envelope["presentation"]["blocks"],
            json!([
                {"summary": IMMEDIATE_STOP_SUMMARY, "detail": collision_line},
                {"summary": unreadable_line, "detail": unreadable_line}
            ])
        );
        Ok(())
    }

    /// The hook states the same line. The status and the message state the incursion.
    #[test]
    fn the_presentation_beside_an_incursion_names_an_ambiguous_attribution()
    -> Result<(), Box<dyn std::error::Error>> {
        let ambiguous =
            test_support::ambiguous_attribution([ReservationId::new(), ReservationId::new()]);
        let incident_id = IncursionIncidentId::new();
        let entered = incursion(ReservationId::new(), &[incident_id]);
        let collided = test_support::collision(ReservationId::new(), ReservationId::new());
        let (collision_line, _) =
            stated(checked_drift(&json!([collided]))?.post_tool_use_rendering())?;
        let beside_incursion = |results: &Value| {
            test_support::permitted_report(&ambiguous, results).map(test_support::drift_envelope)
        };
        let output = beside_incursion(&json!([entered]))?;
        let (attribution_line, effect) =
            stated(Ok(output.post_tool_use_rendering_without_live_incursions()))?;
        assert_eq!(effect, FeedbackEffect::stop(StopCause::AttributionRequired));

        let envelope = serde_json::to_value(output)?;
        assert_eq!(envelope["status"], "incursion");
        assert!(
            envelope["message"]
                .to_string()
                .contains(&incident_id.to_string()),
            "{envelope}"
        );
        assert_eq!(
            envelope["presentation"]["blocks"],
            json!([{"summary": IMMEDIATE_STOP_SUMMARY, "detail": attribution_line}])
        );

        let envelope = serde_json::to_value(beside_incursion(&json!([entered, collided]))?)?;
        assert_eq!(
            envelope["presentation"]["blocks"],
            json!([{
                "summary": IMMEDIATE_STOP_SUMMARY,
                "detail": format!("{collision_line}\n{attribution_line}")
            }])
        );
        Ok(())
    }

    #[test]
    fn refusal_recovery_pending_paths() -> Result<(), Box<dyn std::error::Error>> {
        let id = ReservationId::new();
        let own: ReservationScopePath = "src/lib.rs".parse()?;
        let output = OutputEnvelope::release_outstanding(
            id,
            PendingFiles::new(
                "origin/main".to_owned(),
                vec!["docs/a.md".parse()?, "docs/b.md".parse()?, own.clone()],
                |path| *path == own,
            ),
            CoordinationRunMarkerRetirement::Removed,
            &JudgedBranch::RecordedTarget {
                target: IntegrationTarget::from_branch_argument("main")?,
                commit: "b".repeat(40).parse()?,
            },
            OpenReservationReason::Inline("Merge the work.".to_owned()),
        );
        assert_release_answer(&output, BerthExit::ReservationOpen, "open")?;
        assert_recovery(
            &output,
            &format!(
                "Reservation {id} remains outstanding: its recorded target is main, judged at origin/main (bbbbbbbb). Pending paths: src/lib.rs. 2 other files differ between origin/main and the holder worktree. Merge the work."
            ),
        )?;
        assert_eq!(
            serde_json::to_value(output)?["payload"]["data"]["pending_paths"],
            json!(["docs/a.md", "docs/b.md", "src/lib.rs"])
        );
        Ok(())
    }

    #[test]
    fn an_open_message_names_the_branch_that_judges() -> Result<(), Box<dyn std::error::Error>> {
        let id = ReservationId::new();
        let missing = JudgedBranch::TrunkInPlaceOf {
            missing: IntegrationTarget::from_branch_argument("integration")?,
            commit:  "b".repeat(40).parse()?,
        };
        assert_eq!(
            missing.open_message(id, "origin/main"),
            format!(
                "Reservation {id} remains outstanding. Its recorded target integration does not exist, so origin/main at bbbbbbbb judges it."
            )
        );
        Ok(())
    }

    #[test]
    fn unlanded_files_name_each_way_out_one_time() -> Result<(), Box<dyn std::error::Error>> {
        let id = ReservationId::new();
        let marker = CoordinationRunMarkerRetirement::AlreadyAbsent;
        let files = UnlandedAcceptedFiles::Compared {
            missing:  vec!["missing.rs".parse()?],
            unproved: vec!["changed.rs".parse()?],
        };
        let main = IntegrationTarget::from_branch_argument("main")?;
        let evidence = OutputEnvelope::release_evidence_revalidated(
            id,
            IntegrationEvidenceStatus::NotIntegrated,
            marker.clone(),
            &main,
            &"2".repeat(40).parse()?,
            &ReleaseDiagnostic::Conclusive,
            ReleaseNextStep::Outcome,
        );
        let outstanding = OutputEnvelope::release_outstanding(
            id,
            PendingFiles::new("main".to_owned(), vec!["changed.rs".parse()?], |_| true),
            marker.clone(),
            &JudgedBranch::RecordedTarget {
                target: main,
                commit: "b".repeat(40).parse()?,
            },
            OpenReservationReason::Inline("Merge the work.".to_owned()),
        );
        let replacement = OutputEnvelope::release_resnapshotted(
            PendingFiles::new("main".to_owned(), vec!["first.rs".parse()?], |_| true),
            id,
            "a".repeat(40).parse()?,
            "b".repeat(40).parse()?,
            marker,
        );
        let notices = ReleasePassNotices::Complete {
            unread_targets: Vec::new(),
            local_only:     Vec::new(),
            kept_work:      Vec::new(),
        };
        for (first, status, original) in [
            (
                saved_checkpoint(id, &"a".repeat(40))?,
                "checkpointed",
                json!([]),
            ),
            (replacement, "resnapshotted", json!(["first.rs"])),
        ] {
            let unjudged = outstanding
                .clone()
                .with_checkpoint_detail(CheckpointDetail::Unjudged(
                    "Cannot read the commit.".to_owned(),
                ));
            let answer = first.clone().after_checkpoint(unjudged, id, &notices);
            assert_eq!(
                serde_json::to_value(&answer)?["payload"]["data"]["pending_paths"],
                original
            );
            assert!(!answer.message.contains("changed.rs"));
            for (open, expected) in [
                (evidence.clone(), json!(["missing.rs", "changed.rs"])),
                (outstanding.clone(), json!(["changed.rs"])),
            ] {
                let comparison =
                    open.with_unlanded_accepted_files(id, &files, ReleaseNextStep::Outcome);
                let answer = first.clone().after_checkpoint(comparison, id, &notices);
                assert_release_answer(&answer, BerthExit::ReservationOpen, "open")?;
                let data = &serde_json::to_value(&answer)?["payload"]["data"];
                assert_eq!(data["status"], status);
                assert_eq!(data["pending_paths"], expected);
                let message = answer.message;
                for text in [
                    "missing.rs",
                    "When the files are there",
                    "Check these files",
                    "--integrated-as",
                    "--abandon",
                    "if later work replaced it and each file of the reservation is on the target with its final content",
                ] {
                    assert_eq!(message.matches(text).count(), 1, "{text}: {message}");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn refusal_recovery_uncovered_target() -> Result<(), Box<dyn std::error::Error>> {
        let id = ReservationId::new();
        let output = OutputEnvelope::release_target_uncovered(
            id,
            IntegrationTarget::from_branch_argument("main")?,
            CoverCause::NoCheckout,
            vec![Alert::TargetMissing {
                reservation_id: id,
                target:         IntegrationTarget::from_branch_argument("main")?,
                commands:       Vec::new(),
            }],
        );
        assert!(matches!(output.payload.alerts.as_slice(),
            [Alert::TargetUncovered { waiting_reservations, .. }] if waiting_reservations.as_slice() == [id]));
        assert_release_answer(&output, BerthExit::ReservationUnjudged, "open")?;
        assert_eq!(
            serde_json::to_value(&output)?["payload"]["cause"],
            serde_json::json!({"kind": "target_uncovered", "target": "refs/heads/main"})
        );
        let message = format!(
            "Target main is uncovered; reservation {id} remains outstanding. The target has no checkout. The target owner must register a worktree. Run `cargo-berth release {id}`."
        );
        assert_eq!(serde_json::to_value(&output)?["message"], message);
        assert_eq!(
            output.render_text(),
            format!("{message}\n{}", output.payload.alerts[0])
        );
        let answer = saved_checkpoint(id, &"a".repeat(40))?.after_checkpoint(
            output,
            id,
            &ReleasePassNotices::Incomplete,
        );
        assert!(answer.message.contains("Target main is uncovered"));
        assert!(!answer.message.contains("could not find out"));
        Ok(())
    }

    #[test]
    fn refusal_recovery_board() -> Result<(), Error> {
        let id = ReservationId::new();
        let output = OutputEnvelope::reservation_lifecycle_query_rejected(
            super::ReservationLifecycleQueryRejection::UnknownReservation { reservation_id: id },
        );
        assert_recovery(
            &output,
            &format!(
                "Reservation {id} does not exist. Run `cargo-berth board --json` to list reservations."
            ),
        )
    }

    #[test]
    fn refusal_recovery_replay() -> Result<(), Error> {
        let id = ReservationId::new();
        let output = OutputEnvelope::replay_failure(
            CommandVerb::Board,
            Path::new("/repo/journal"),
            &ReservationReplayError::UnknownReservation(id),
        );
        assert_recovery(
            &output,
            &format!(
                "reservation replay failed for /repo/journal: journal operation names unknown reservation {id}. Review the journal. If the retained order is invalid and you can discard it, run `cargo-berth init --reinitialize-after-review --json`."
            ),
        )
    }

    #[test]
    fn refusal_recovery_contention() -> Result<(), Error> {
        let output = OutputEnvelope::transaction_error(
            CommandVerb::Claim,
            &super::LedgerTransactionError::LockContention("/repo/lock".into()),
        );
        let error = super::LedgerTransactionError::LockContention("/repo/lock".into());
        assert_recovery(
            &output,
            &format!(
                "{error} After the lock clears, run `cargo-berth board --json` to check the ledger."
            ),
        )
    }

    #[test]
    fn refusal_recovery_arguments() -> Result<(), Error> {
        for verb in [
            CommandVerb::Check,
            CommandVerb::Claim,
            CommandVerb::Release,
            CommandVerb::Sequence,
            CommandVerb::Integrate,
            CommandVerb::Resolve,
        ] {
            let output = OutputEnvelope::invalid_input(verb, "Invalid argument.");
            assert_recovery(
                &output,
                &format!(
                    "Invalid argument. Run `cargo-berth {} --help` to check the arguments.",
                    verb.as_str()
                ),
            )?;
        }
        Ok(())
    }

    #[test]
    fn refusal_recovery_selection() -> Result<(), Error> {
        for verb in [
            CommandVerb::Board,
            CommandVerb::Drift,
            CommandVerb::Renew,
            CommandVerb::Retarget,
        ] {
            let output = OutputEnvelope::invalid_input(verb, "Unknown reservation.");
            assert_recovery(
                &output,
                "Unknown reservation. Run `cargo-berth board --json` to list reservations.",
            )?;
        }
        Ok(())
    }

    #[test]
    fn refusal_recovery_claim() -> Result<(), Error> {
        let id = ReservationId::new();
        assert_recovery(
            &OutputEnvelope::claim_scopes_already_held(id),
            &format!(
                "Reservation {id} already holds every requested scope. No scope was added. Run `cargo-berth board --reservation {id} --json` to check its scopes."
            ),
        )
    }

    fn saved_checkpoint(
        id: ReservationId,
        tip: &str,
    ) -> Result<OutputEnvelope, Box<dyn StandardError>> {
        checkpoint_with_mapping(id, tip, SessionIdentityMappingPublication::Published)
    }

    fn checkpoint_with_mapping(
        id: ReservationId,
        tip: &str,
        publication: SessionIdentityMappingPublication,
    ) -> Result<OutputEnvelope, Box<dyn StandardError>> {
        Ok(OutputEnvelope::release_checkpointed(
            PendingFiles::new("main".to_owned(), Vec::new(), |_| true),
            id,
            tip.parse()?,
            "b".repeat(40).parse()?,
            CoordinationRunMarkerRetirement::Removed,
            publication,
        ))
    }

    #[test]
    fn a_refusal_after_a_checkpoint_keeps_one_command() -> Result<(), Box<dyn StandardError>> {
        let id = ReservationId::new();
        let command = format!("Run `cargo-berth release {id}`.");
        let refusal = OutputEnvelope::invalid_with_recovery(
            CommandVerb::Release,
            &format!("Git cannot read the commit. {command}"),
        )
        .with_release_reservation_state(ReleaseReservationState::OPEN);
        let answer = saved_checkpoint(id, &"a".repeat(40))?.after_checkpoint(
            refusal,
            id,
            &ReleasePassNotices::Incomplete,
        );
        let message = answer.render_text();
        assert_eq!(message.matches(command.as_str()).count(), 1);
        Ok(())
    }

    #[test]
    fn the_last_complete_pass_supplies_alerts_and_maintenance() -> Result<(), Box<dyn StandardError>>
    {
        let id = ReservationId::new();
        let first = saved_checkpoint(id, &"a".repeat(40))?.with_retention_maintenance(
            &RetentionMaintenance::Deferred(Box::new(DeferredMaintenance::CommitRefs(vec![
                "deferred".to_owned(),
            ]))),
        );
        let alert = Alert::TargetMissing {
            reservation_id: id,
            target:         IntegrationTarget::from_branch_argument("integration")?,
            commands:       vec![format!("cargo-berth retarget {id} --target <branch>")],
        };
        let second = OutputEnvelope::invalid_with_recovery(CommandVerb::Release, "Cannot compare.")
            .with_release_reservation_state(ReleaseReservationState::OPEN)
            .with_alerts(vec![alert.clone()]);
        let notices = ReleasePassNotices::Complete {
            unread_targets: vec!["Cannot read integration.".to_owned()],
            local_only:     vec!["Used the local topic branch.".to_owned()],
            kept_work:      vec![
                "Another reservation kept a commit.".to_owned(),
                "Both passes saw this commit.".to_owned(),
            ],
        };
        let answer = first.clone().after_checkpoint(second, id, &notices);
        let earlier = || ReleasePassNotices::Complete {
            unread_targets: vec!["Cannot read main.".to_owned()],
            local_only:     vec![
                "Used the local main branch.".to_owned(),
                "Used the local topic branch.".to_owned(),
            ],
            kept_work:      vec![
                "First reservation kept a commit.".to_owned(),
                "Both passes saw this commit.".to_owned(),
            ],
        };
        let answer = earlier().publish(notices, answer);
        let text = answer.render_text();
        assert!(text.contains("Cannot compare."));
        assert!(!text.contains("Cannot read main."));
        assert!(text.contains("Cannot read integration."));
        assert_eq!(text.matches("Used the local main branch.").count(), 1);
        assert_eq!(text.matches("Used the local topic branch.").count(), 1);
        assert_eq!(text.matches("First reservation kept a commit.").count(), 1);
        assert_eq!(
            text.matches("Another reservation kept a commit.").count(),
            1
        );
        assert_eq!(text.matches("Both passes saw this commit.").count(), 1);
        assert_eq!(text.matches("TARGET MISSING").count(), 1);
        assert_eq!(answer.payload.alerts, vec![alert]);
        assert!(!answer.has_deferred_maintenance());
        let failed = OutputEnvelope::transaction_error(
            CommandVerb::Release,
            &LedgerTransactionError::LockContention("/repo/lock".into()),
        )
        .with_release_reservation_state(ReleaseReservationState::OPEN);
        let answer = first.after_checkpoint(failed, id, &ReleasePassNotices::Incomplete);
        let answer = earlier().publish(ReleasePassNotices::Incomplete, answer);
        assert!(answer.render_text().contains("Cannot read main."));
        assert!(answer.has_deferred_maintenance());
        Ok(())
    }

    #[test]
    fn refusal_recovery_checkpoint() -> Result<(), Box<dyn StandardError>> {
        let id = ReservationId::new();
        let tip = "a".repeat(40);
        let output = saved_checkpoint(id, &tip)?;
        assert_release_answer(&output, BerthExit::ReservationOpen, "open")?;
        assert_recovery(
            &output,
            &format!(
                "Reservation {id} is outstanding at protected tip {tip}. The checkpoint is saved."
            ),
        )?;
        let before = serde_json::to_value(&output)?;
        let failed = OutputEnvelope::release_evidence_revalidated(
            id,
            IntegrationEvidenceStatus::ObjectUnknown,
            CoordinationRunMarkerRetirement::AlreadyAbsent,
            &IntegrationTarget::from_branch_argument("main")?,
            &tip.parse()?,
            &ReleaseDiagnostic::GitFailure("Git cannot read the tree".to_owned()),
            ReleaseNextStep::Outcome,
        );
        let saved = output.after_checkpoint(failed, id, &ReleasePassNotices::Incomplete);
        assert_release_answer(&saved, BerthExit::ReservationOpen, "open")?;
        assert_eq!(serde_json::to_value(&saved)?["payload"], before["payload"]);
        let text = saved.render_text();
        assert!(text.contains(
            "could not find out if the integration target has the work of the checkpoint"
        ));
        assert!(text.contains("Git cannot read the tree"));
        assert!(text.contains(&format!("cargo-berth release {id}")));
        Ok(())
    }

    #[test]
    fn refusal_recovery_unknown_evidence() -> Result<(), Box<dyn std::error::Error>> {
        let id = ReservationId::new();
        let tip = "a".repeat(40);
        let target = IntegrationTarget::from_branch_argument("main")?;
        let output = OutputEnvelope::release_already_settled(
            id,
            ReleaseDisposition::Integrated,
            IntegrationEvidenceStatus::ObjectUnknown,
            &target,
            &tip.parse()?,
            &ReleaseDiagnostic::GitFailure("Git could not compare the scoped patches".to_owned()),
        );
        assert_release_answer(&output, BerthExit::Clear, "already_ended")?;
        assert_recovery(
            &output,
            &format!(
                "Reservation {id} was already released. Git could not compare the scoped patches. No Git object is known to be missing. Run `cargo-berth release {id}` again."
            ),
        )?;
        let other = ReservationId::new();
        let first = saved_checkpoint(id, &tip)?.with_alerts(vec![Alert::TargetUncovered {
            target:               IntegrationTarget::from_branch_argument("integration")?,
            waiting_reservations: vec![id, other],
            cause:                CoverCause::NoCheckout,
        }]);
        let reconciled = OutputEnvelope::release_reconciled_evidence(
            id,
            &ReleaseDisposition::Integrated,
            IntegrationEvidenceStatus::ObjectUnknown,
            &target,
            &tip.parse()?,
            &ReleaseDiagnostic::GitFailure("Git could not compare the scoped patches".to_owned()),
        );
        for second in [output, reconciled] {
            let answer =
                first
                    .clone()
                    .after_checkpoint(second, id, &ReleasePassNotices::Incomplete);
            assert_release_answer(&answer, BerthExit::Clear, "ended_now")?;
            assert!(answer.message.contains("ended while this release ran"));
            assert!(
                answer
                    .message
                    .contains("Git could not compare the scoped patches")
            );
            assert!(!answer.message.contains("was already released"));
            assert!(
                matches!(answer.payload.alerts.as_slice(), [Alert::TargetUncovered { waiting_reservations, .. }] if waiting_reservations.as_slice() == [other])
            );
        }
        Ok(())
    }

    #[test]
    fn settled_release_reports_lost_evidence_after_trunk_rewrite()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_lost_evidence(
            IntegrationEvidenceStatus::TrunkRewritten,
            OutputStatus::TrunkRewritten,
        )
    }

    #[test]
    fn settled_release_reports_lost_evidence_when_not_integrated()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_lost_evidence(
            IntegrationEvidenceStatus::NotIntegrated,
            OutputStatus::Outstanding,
        )
    }

    fn assert_lost_evidence(
        evidence: IntegrationEvidenceStatus,
        status: OutputStatus,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let commit = "b".repeat(40);
        let target = IntegrationTarget::from_branch_argument("init/catalyst")?;
        let id = ReservationId::new();
        let settled = OutputEnvelope::release_already_settled(
            id,
            ReleaseDisposition::Integrated,
            evidence,
            &target,
            &commit.parse()?,
            &ReleaseDiagnostic::Conclusive,
        );
        assert_eq!(settled.status, status);
        assert_release_answer(&settled, BerthExit::BlockedByOrdering, "already_ended")?;
        assert!(settled.message.contains("Integration evidence is now lost"));
        assert!(
            !settled
                .message
                .contains("The work reached its integration target")
        );
        assert!(settled.message.contains("refs/heads/init/catalyst"));
        assert!(settled.message.contains(&commit));
        assert!(settled.message.contains("Restore the commit"));
        let answer = saved_checkpoint(id, &commit)?.after_checkpoint(
            settled.clone(),
            id,
            &ReleasePassNotices::Incomplete,
        );
        assert_eq!(answer, settled);
        Ok(())
    }

    fn assert_mapping_failures(
        id: ReservationId,
        oid: &str,
        settled: &OutputEnvelope,
    ) -> Result<(), Box<dyn StandardError>> {
        let failure = |text: &str| SessionIdentityMappingPublication::Unavailable {
            diagnostic: text.to_owned(),
        };
        let released = |text| {
            OutputEnvelope::released(
                id,
                ReleaseDisposition::Integrated,
                CoordinationRunMarkerRetirement::Removed,
                failure(text),
            )
        };
        let saved = checkpoint_with_mapping(id, oid, failure("first failure"))?;
        for (first, second, first_count, second_count) in [
            (saved_checkpoint(id, oid)?, released("second failure"), 0, 1),
            (saved.clone(), settled.clone(), 1, 0),
            (saved.clone(), released("first failure"), 1, 0),
            (saved, released("second failure"), 1, 1),
        ] {
            let answer = first.after_checkpoint(second, id, &ReleasePassNotices::Incomplete);
            assert_release_answer(&answer, BerthExit::Clear, "ended_now")?;
            assert!(answer.message.contains("ended while this release ran"));
            assert_eq!(answer.message.matches("first failure").count(), first_count);
            assert_eq!(
                answer.message.matches("second failure").count(),
                second_count
            );
        }
        Ok(())
    }

    #[test]
    fn release_messages_describe_the_outcome() -> Result<(), Box<dyn std::error::Error>> {
        let id = ReservationId::new();
        let oid = "a".repeat(40);
        let evidence = IntegrationEvidenceStatus::Integrated {
            trunk_oid: oid.parse()?,
            proof:     crate::reservation::IntegrationProof::default(),
            witness:   crate::reservation::IntegrationWitness::default(),
        };
        let target = IntegrationTarget::from_branch_argument("main")?;
        let commit = oid.parse()?;
        let settled = OutputEnvelope::release_already_settled(
            id,
            ReleaseDisposition::Integrated,
            evidence,
            &target,
            &commit,
            &ReleaseDiagnostic::Conclusive,
        );
        assert_release_answer(&settled, BerthExit::Clear, "already_ended")?;
        assert_eq!(
            settled.message,
            format!(
                "Reservation {id} was already released. The work reached its integration target. Integration target commit {oid} still carries its integration evidence. This release changed nothing."
            )
        );
        let settled = OutputEnvelope::release_already_settled(
            id,
            ReleaseDisposition::KeptOnBranch("later".parse()?),
            IntegrationEvidenceStatus::NotIntegrated,
            &target,
            &commit,
            &ReleaseDiagnostic::Conclusive,
        );
        assert_eq!(
            settled.message,
            format!(
                "Reservation {id} was already released. The release kept the work: later. This release changed nothing. Run `cargo-berth board --reservation {id} --json` to inspect the disposition."
            )
        );
        assert_mapping_failures(id, &oid, &settled)?;
        let unchanged = serde_json::from_value(serde_json::json!({"target_commit":oid}))?;
        for (disposition, outcome) in [
            (
                ReleaseDisposition::Integrated,
                "The work reached its integration target".to_owned(),
            ),
            (
                ReleaseDisposition::RewrittenIntegration(oid.parse()?),
                format!("Commit {oid} contains the rewritten work"),
            ),
            (
                ReleaseDisposition::UnchangedScopes(unchanged),
                format!("The reserved paths match target commit {oid}"),
            ),
            (
                ReleaseDisposition::Abandoned("obsolete".parse()?),
                "The owner abandoned the work: obsolete".to_owned(),
            ),
            (
                ReleaseDisposition::RetiredOrphan("gone".parse()?),
                "cargo-berth retired the orphaned reservation: gone".to_owned(),
            ),
        ] {
            let expected = format!("Reservation {id} released. {outcome}.");
            let released = OutputEnvelope::released(
                id,
                disposition.clone(),
                CoordinationRunMarkerRetirement::Removed,
                SessionIdentityMappingPublication::Published,
            );
            assert_eq!(released.message, expected);
            let resolved = OutputEnvelope::resolved(super::ResolvePayload::Released {
                reservation_id: id,
                disposition,
                session_mapping_publication: SessionIdentityMappingPublication::Published,
            });
            assert_eq!(resolved.message, expected);
        }
        Ok(())
    }

    #[test]
    fn refusal_recovery_object_unknown_ordering_refusal_asks_release_for_the_cause()
    -> Result<(), Box<dyn std::error::Error>> {
        let predecessor = ReservationId::new();
        let successor = ReservationId::new();
        let edge_id = EdgeId::new();
        let hold = IntegrationHold::OrderingEdge {
            edge_id,
            predecessor,
            successor,
            ordering_target: EdgeOrderingTarget::SharedTarget(
                IntegrationTarget::from_branch_argument("integration")?,
            ),
            scopes: ReservationScopeSet::try_from(vec![ReservationScope {
                path: "src/shared.rs".parse::<ReservationScopePath>()?,
                kind: ScopeKind::File,
            }])?,
            reason: "predecessor first".parse::<OrderingReason>()?,
            readiness: EdgeReadiness::Holding {
                hold: EdgeHold::PredecessorNotOnOrderingTarget {
                    evidence: UnintegratedPredecessorEvidence::PredecessorUnknown,
                },
            },
        };
        let rendered = super::integration_hold_message(
            successor,
            &hold,
            super::IntegrationPathListing::Listed,
        );
        assert_eq!(
            rendered,
            format!(
                "Ordering edge {edge_id} waits on reservation {predecessor}; covered paths: file:src/shared.rs; recorded reason: predecessor first; recovery: Berth cannot verify reservation {predecessor} against integration. Run `cargo-berth release {predecessor}` to read the cause and its repair. After the repair, run `cargo-berth integrate {successor}`."
            )
        );
        assert!(!rendered.contains(&format!("integrate {predecessor}")));
        assert!(!rendered.contains("missing Git objects"));
        Ok(())
    }

    #[test]
    fn a_recovery_that_rebases_first_keeps_a_branch() -> Result<(), Box<dyn std::error::Error>> {
        let successor = ReservationId::new();
        let trunk =
            EdgeOrderingTarget::RepositoryTrunk(IntegrationTarget::from_branch_argument("main")?);
        assert_eq!(
            super::ordering_edge_recovery(
                successor,
                ReservationId::new(),
                &trunk,
                EdgeReadiness::Holding {
                    hold: EdgeHold::AwaitingSuccessorIncorporation,
                },
            ),
            format!(
                "First run `git branch <name> HEAD`, because a rewrite can remove the last ref of a commit. Then rebase this worktree onto current main so it incorporates the predecessor. Run `cargo-berth integrate {successor}`"
            )
        );
        Ok(())
    }

    /// `cargo-berth release` reads only the predecessor, so it cannot state these causes.
    #[test]
    fn ordering_edge_recovery_names_the_failed_check() -> Result<(), Box<dyn std::error::Error>> {
        let predecessor = ReservationId::new();
        let successor = ReservationId::new();
        let trunk = IntegrationTarget::from_branch_argument("main")?;
        let cross_target = EdgeOrderingTarget::CrossTarget {
            predecessor: IntegrationTarget::from_branch_argument("integration")?,
            trunk:       trunk.clone(),
        };
        let unreadable = EdgeOrderingTarget::Unreadable(trunk);
        for (evidence, ordering_target, expected) in [
            (
                UnintegratedPredecessorEvidence::SuccessorUnknown,
                &cross_target,
                format!(
                    "Berth cannot compare reservation {predecessor} with the `HEAD` of the worktree that holds reservation {successor}. Make sure that `git log -1` works in that worktree. Then run `cargo-berth integrate {successor}`"
                ),
            ),
            (
                UnintegratedPredecessorEvidence::SuccessorWorktreeMissing,
                &cross_target,
                format!(
                    "Berth finds no worktree that holds reservation {successor}. First, land integration on main. Then make a worktree for the branch of reservation {successor}, and run `cargo-berth resolve {successor} --recovered` in it. Then run `cargo-berth integrate {successor}` there"
                ),
            ),
            (
                UnintegratedPredecessorEvidence::SuccessorWorktreeUnverified,
                &cross_target,
                format!(
                    "Git lists a worktree at the recorded folder of reservation {successor}, but Berth cannot verify that it holds the reservation. First, restore access to that folder. Then run `cargo-berth integrate {successor}` in it. If a different worktree uses that folder, land integration on main. Then run `cargo-berth resolve {successor} --recovered` in a worktree for the branch of reservation {successor}"
                ),
            ),
            (
                UnintegratedPredecessorEvidence::ComparisonFailed,
                &cross_target,
                format!(
                    "Git could not compare reservation {predecessor} with the work of reservation {successor}. Run `cargo-berth integrate {successor}` again. If the comparison fails again, land integration on main"
                ),
            ),
            (
                UnintegratedPredecessorEvidence::TargetUnknown,
                &unreadable,
                format!(
                    "Berth cannot read branch main, which orders these reservations. Run `git log -1 refs/heads/main` to read the cause. Repair that branch, then run `cargo-berth integrate {successor}`"
                ),
            ),
        ] {
            assert_eq!(
                super::ordering_edge_recovery(
                    successor,
                    predecessor,
                    ordering_target,
                    EdgeReadiness::Holding {
                        hold: EdgeHold::PredecessorNotOnOrderingTarget { evidence },
                    },
                ),
                expected
            );
        }
        Ok(())
    }

    #[test]
    fn envelope_round_trips_with_its_additive_payload_field() {
        let output_envelope = OutputEnvelope::unimplemented(CommandVerb::Board);
        let serialized_envelope = serde_json::to_string(&output_envelope);

        assert!(
            serialized_envelope
                .as_ref()
                .is_ok_and(|serialized_envelope| serialized_envelope.contains("\"payload\""))
        );
        assert!(
            serialized_envelope
                .and_then(
                    |serialized_envelope| serde_json::from_str::<OutputEnvelope>(
                        &serialized_envelope
                    )
                )
                .is_ok_and(|round_tripped| round_tripped == output_envelope)
        );
    }

    #[test]
    fn named_replay_failures_carry_exact_reasons_subjects_and_hard_stops()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = REPLAY_RESERVATION_ID.parse()?;
        for (error, reason) in [
            (
                ReservationReplayError::WidenRequiresUnreleased(reservation_id),
                "widen_requires_unreleased",
            ),
            (
                ReservationReplayError::InvalidLifecycleTransition(
                    reservation_id,
                    LifecycleTransitionError::ResnapshotRequiresOutstanding,
                ),
                "resnapshot_requires_outstanding",
            ),
            (
                ReservationReplayError::IntegrationProofSubjectRevisionExhausted(reservation_id),
                "integration_proof_subject_revision_exhausted",
            ),
            (
                ReservationReplayError::ActiveScopedPatchComparison(reservation_id),
                "active_scoped_patch_comparison",
            ),
            (
                ReservationReplayError::IntegrationProofSubjectMismatch(reservation_id),
                "integration_proof_subject_mismatch",
            ),
        ] {
            let envelope = OutputEnvelope::replay_failure(
                CommandVerb::Release,
                super::Path::new("/ledger/journal.ndjson"),
                &error,
            );
            let serialized = serde_json::to_value(envelope)?;
            assert_eq!(
                serialized["payload"]["data"],
                json!({
                    "reason": reason,
                    "subject": {"kind": "reservation", "id": REPLAY_RESERVATION_ID},
                    "effect": "hard_stop",
                })
            );
            assert_eq!(serialized["status"], "ledger_unreadable");
            assert_eq!(serialized["exit_code"], 4);
        }
        Ok(())
    }

    #[test]
    fn drift_verb_uses_its_frozen_serde_spelling() {
        assert!(
            serde_json::to_string(&CommandVerb::Drift)
                .is_ok_and(|serialized| serialized == "\"drift\"")
        );
        assert_eq!(
            serde_json::from_str::<CommandVerb>("\"drift\"").ok(),
            Some(CommandVerb::Drift)
        );
    }

    #[test]
    fn init_preserves_legacy_text_and_accepts_payloads_without_enrollment()
    -> Result<(), Box<dyn std::error::Error>> {
        let output_envelope = OutputEnvelope::initialized(
            LedgerInitialization {
                ledger:        InitializationState::Created,
                configuration: InitializationState::Existing,
            },
            &[],
            crate::worktree::WorktreeEnrollmentReport::default(),
            None,
        );

        assert_eq!(output_envelope.status, OutputStatus::Initialized);
        assert_eq!(output_envelope.exit_code, crate::exit::BerthExit::Clear);
        assert_eq!(output_envelope.message, super::INITIALIZED_MESSAGE);
        let mut serialized = serde_json::to_value(&output_envelope)?;
        assert_eq!(
            serialized["payload"]["data"]["enrollment"],
            json!({"enrolled": [], "overlaps": [], "failures": []})
        );
        let Some(data) = serialized["payload"]["data"].as_object_mut() else {
            return Err("initialization data must be an object".into());
        };
        data.remove("enrollment");
        assert_eq!(
            serde_json::from_value::<OutputEnvelope>(serialized)?,
            output_envelope
        );
        Ok(())
    }

    #[test]
    fn refusal_recovery_current_directory_failure_names_the_command_and_operation() {
        let error = LedgerError::current_directory(std::io::Error::other("directory removed"));
        for (verb, command) in [
            (CommandVerb::Board, "board"),
            (CommandVerb::Check, "check"),
            (CommandVerb::Claim, "claim"),
            (CommandVerb::Drift, "drift"),
            (CommandVerb::Identity, "identity"),
            (CommandVerb::Init, "init"),
            (CommandVerb::Integrate, "integrate"),
            (CommandVerb::Release, "release"),
            (CommandVerb::Renew, "renew"),
            (CommandVerb::Resolve, "resolve"),
            (CommandVerb::Retarget, "retarget"),
            (CommandVerb::Sequence, "sequence"),
        ] {
            assert_eq!(
                OutputEnvelope::ledger_unreadable(verb, &error).message,
                format!(
                    "cargo-berth {command} failed. Cannot resolve the current directory: directory removed. Enter an accessible worktree. Run `git status`."
                )
            );
        }
    }

    #[test]
    fn refusal_recovery_failed_init_has_no_initialization_facts() {
        let error = LedgerError::io(
            "read the journal",
            std::path::Path::new("/repo/.git/cargo-berth/journal.ndjson"),
            std::io::Error::other("permission denied"),
        );
        let output_envelope = OutputEnvelope::ledger_unreadable(CommandVerb::Init, &error);
        assert_eq!(
            output_envelope.message,
            "cargo-berth init failed. Cannot read the journal at /repo/.git/cargo-berth/journal.ndjson: permission denied. Restore access to the ledger. Run `cargo-berth init`."
        );

        assert_eq!(output_envelope.payload.facts, super::OutputFacts::NoFacts);
        assert!(
            serde_json::to_string(&output_envelope.payload).is_ok_and(|payload| !payload
                .contains("ledger")
                && !payload.contains("configuration"))
        );
    }

    #[test]
    fn unconfigured_and_unreadable_checks_have_distinct_presentations_at_exit_four() {
        let expected_configuration_path = PathBuf::from(".claude/config/berth.toml");
        let malformed = LedgerError::Config(ConfigError::UnknownKey("porthole".to_owned()));

        let unconfigured =
            OutputEnvelope::unconfigured(CommandVerb::Check, &expected_configuration_path);
        let ledger_unreadable = OutputEnvelope::ledger_error(CommandVerb::Check, &malformed);

        assert_eq!(unconfigured.status, OutputStatus::Unconfigured);
        assert_eq!(ledger_unreadable.status, OutputStatus::LedgerUnreadable);
        assert_eq!(
            unconfigured.exit_code,
            crate::exit::BerthExit::LedgerUnreadable
        );
        assert_eq!(
            ledger_unreadable.exit_code,
            crate::exit::BerthExit::LedgerUnreadable
        );
        assert_eq!(
            unconfigured.presentation,
            EnvelopePresentation::NothingToShow
        );
        assert!(matches!(
            &ledger_unreadable.presentation,
            EnvelopePresentation::RenderedBlocks { blocks }
                if matches!(
                    blocks.as_slice(),
                    [block]
                        if block.summary == LEDGER_UNREADABLE_FAIL_OPEN_MESSAGE
                            && block.detail == ledger_unreadable.message
                )
        ));
        assert!(
            unconfigured
                .message
                .contains(&expected_configuration_path.display().to_string())
        );
    }

    #[test]
    fn ledger_error_keeps_its_prefix_for_a_malformed_configuration() {
        let malformed = LedgerError::Config(ConfigError::UnknownKey("porthole".to_owned()));

        let unreadable = OutputEnvelope::ledger_error(CommandVerb::Init, &malformed);

        assert_eq!(unreadable.status, OutputStatus::LedgerUnreadable);
        assert_eq!(unreadable.presentation, EnvelopePresentation::NotProvided);
        assert!(unreadable.message.ends_with(
            "Correct the branch or configuration in berth.toml. Run `cargo-berth board --json`."
        ));
        assert!(
            unreadable
                .message
                .contains("ledger configuration failed: unknown berth configuration key: porthole")
        );
    }

    #[test]
    fn unconfigured_post_commit_rendering_is_silent() {
        let output_envelope = OutputEnvelope::unconfigured(
            CommandVerb::Drift,
            &PathBuf::from(".claude/config/berth.toml"),
        );

        assert_eq!(
            output_envelope.presentation,
            EnvelopePresentation::NothingToShow
        );
        assert!(matches!(
            output_envelope.post_commit_rendering(),
            PostCommitRendering::Silent
        ));
    }

    #[test]
    fn refusal_recovery_limits_and_ordering_rejections_name_the_subject() {
        let first = ReservationId::new();
        let then = ReservationId::new();
        assert_eq!(
            OutputEnvelope::sequence_rejected(first, first, SequenceRejectionKind::SameEndpoint)
                .message,
            format!(
                "Cannot order reservation {first} before itself. An ordering edge requires two different reservations. Run `cargo-berth board --json` to inspect the reservations and their order."
            )
        );
        assert_eq!(
            OutputEnvelope::sequence_rejected(first, then, SequenceRejectionKind::Duplicate)
                .message,
            format!(
                "Ordering edge {first} before {then} already exists. Run `cargo-berth board --json` to inspect the reservations and their order."
            )
        );
        assert_eq!(
            OutputEnvelope::sequence_rejected(
                first,
                then,
                SequenceRejectionKind::AmbiguousDeferral
            )
            .message,
            format!(
                "Reservations {first} and {then} recorded deferrals in both directions. Run `cargo-berth board --json` to inspect the reservations and their order."
            )
        );
        assert_eq!(
            OutputEnvelope::sequence_rejected(
                first,
                then,
                SequenceRejectionKind::OrderingEdgeLimitReached { maximum: 2 }
            )
            .message,
            format!(
                "Cannot order {first} before {then}. The configured limit is 2 ordering edges. Run `cargo-berth board --json` to inspect the reservations and their order."
            )
        );
        let directory = Path::new("/repo");
        assert_eq!(
            OutputEnvelope::reservation_limit_reached(2, directory).message,
            "Cannot claim at /repo. The repository has reached its limit of 2 live reservations. Run `cargo-berth board --json` to inspect the reservations and their order."
        );
        assert_eq!(
            OutputEnvelope::check_reservation_limit_reached(2, Path::new("/ledger/journal"))
                .message,
            "Cannot reserve paths during check. The journal at /ledger/journal has reached the limit of 2 live reservations. Run `cargo-berth board --json` to inspect the reservations and their order."
        );
        assert_eq!(
            OutputEnvelope::claim_ordering_edge_limit_reached(2, directory).message,
            "Cannot record the claim answer at /repo. Its edges would exceed the limit of 2 ordering edges. Run `cargo-berth board --json` to inspect the reservations and their order."
        );
    }

    /// After a Bash call, the hook shows no text for this failure.
    #[test]
    fn a_lock_timeout_is_not_a_completed_check() {
        let output = OutputEnvelope::transaction_error(
            CommandVerb::Drift,
            &LedgerTransactionError::LockContention(PathBuf::from("mutation.lock")),
        );

        assert_eq!(output.drift_check_end(), DriftCheckEnd::NotCompleted);
    }

    #[test]
    fn terminal_view_failure_has_its_own_status_and_exit_code() {
        let output_envelope = OutputEnvelope::terminal_view_failed_after_board_opened(
            Path::new("/repo"),
            "terminal disconnected",
        );

        assert_eq!(output_envelope.status, OutputStatus::TerminalViewFailed);
        assert_eq!(
            output_envelope.exit_code,
            crate::exit::BerthExit::TerminalViewFailed
        );
        assert_eq!(output_envelope.payload.facts, super::OutputFacts::NoFacts);
        assert_eq!(
            OutputEnvelope::terminal_opening_notice(Path::new("/repo"), "offline"),
            "\nCannot open the terminal board at /repo: offline. Run `cargo-berth board --json` instead."
        );
        assert_eq!(
            output_envelope.message,
            "The terminal board at /repo failed after it opened: terminal disconnected. Run `cargo-berth board --json` instead."
        );
    }
}
