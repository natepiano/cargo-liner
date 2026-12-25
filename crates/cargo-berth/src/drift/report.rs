//! The serialized drift report, its per-reservation results, and their effects.

use std::collections::BTreeSet;
use std::error::Error;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

use super::identity::DriftScopeAcquisition;
use crate::feedback_effect::FactEffect;
use crate::feedback_effect::StopCause;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ids::WireOrderedReservationIds;
use crate::ledger::CollisionPathSet;
use crate::ledger::ForeignReservationIdSet;
use crate::ledger::IncursionIncidentId;
use crate::ledger::IncursionPathSet;
use crate::ledger::ReservationScopeAdditionSet;
use crate::ledger::ReservationScopeRemovalSet;
use crate::ledger::ReservationScopeSet;
use crate::reservation::ReservationConflict;
use crate::verb::claim::ReservationAcquisition;

/// A completed comparison and a deferred check carry different facts.
///
/// Completed reports retain their existing wire shape. A not-checked result cannot carry
/// unchanged reservations, scope authorization, or an algorithm that never ran.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(untagged)]
pub(crate) enum DriftOutcome {
    Checked(Box<DriftReport>),
    NotChecked { not_checked: DriftNotCheckedReason },
}

/// Why drift could not compare the worktree this invocation.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DriftNotCheckedReason {
    GitOperationInProgress,
}

/// The comparison algorithm that actually produced one report.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum DriftComparisonMode {
    /// A valid cache enabled the two-command delta.
    CheapDelta,
    /// The caller selected the complete phase-start comparison.
    FullPhaseStart,
    /// An absent or unreadable cache required the complete comparison.
    FullPhaseStartFallback,
}

/// One complete drift report, possibly covering several commit-hook subjects.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct DriftReport {
    /// The comparison that actually ran.
    pub(super) comparison:        DriftComparisonMode,
    /// How paths outside the acting run's reservations were attributed.
    #[serde(rename = "widening")]
    pub(crate) path_attribution:  DriftPathAttributionOutcome,
    /// One result for every selected reservation.
    pub(crate) results:           Vec<ReservationDriftResult>,
    /// Whether this invocation may still take or widen scopes in this worktree.
    ///
    /// Observation and classification never depended on this answer, so the report carries it
    /// beside them rather than in place of them: a refused run's report still states every
    /// consequence the commit had, and states the refusal too.
    pub(crate) scope_acquisition: DriftScopeAcquisition,
    /// The files that commits before `HEAD` changed and no reservation holds.
    ///
    /// Only the message names them. They are no effect, and they stop no run.
    #[serde(skip)]
    pub(crate) unreserved_files:  Vec<ReservationScopePath>,
}

impl DriftReport {
    pub(super) fn unchanged(
        drift_comparison_mode: DriftComparisonMode,
        reservation_ids: &[ReservationId],
    ) -> Self {
        Self {
            comparison:        drift_comparison_mode,
            path_attribution:  DriftPathAttributionOutcome::NotNeeded,
            scope_acquisition: DriftScopeAcquisition::Permitted,
            unreserved_files:  Vec::new(),
            results:           reservation_ids
                .iter()
                .map(|reservation_id| ReservationDriftResult::Unchanged {
                    reservation_id: *reservation_id,
                })
                .collect(),
        }
    }

    /// Return whether a blocking effect or unresolved attribution requires a stop.
    pub(crate) fn has_blocking_effect(&self) -> bool {
        matches!(
            self.path_attribution,
            DriftPathAttributionOutcome::Ambiguous { .. }
                | DriftPathAttributionOutcome::IncursionDetected { .. }
        ) || self.results.iter().any(ReservationDriftResult::blocks)
    }

    /// Return each cause this report has to stop the run, except its [`DriftEffect::Incursion`]
    /// effects.
    ///
    /// A later reconciliation decides whether a [`DriftEffect::Incursion`] still stops the run. The
    /// causes come from these facts and not from the rendered lines, because one line can state
    /// several of them.
    /// The code names each field of [`DriftReport`] and each variant of [`ReservationDriftResult`],
    /// and each `fact_effect` names each variant of its type. A new fact then cannot compile
    /// without a decision about its [`FactEffect`].
    pub(crate) fn stop_causes_beside_incursion_effects(&self) -> BTreeSet<StopCause> {
        let Self {
            comparison: _,
            path_attribution,
            results,
            scope_acquisition: _,
            unreserved_files: _,
        } = self;
        let mut fact_effects = vec![
            path_attribution.fact_effect(),
            self.scope_acquisition_effect(),
        ];
        for result in results {
            match result {
                ReservationDriftResult::Changed { effects, .. } => fact_effects.extend(
                    effects
                        .as_slice()
                        .iter()
                        .filter(|drift_effect| {
                            !matches!(drift_effect, DriftEffect::Incursion { .. })
                        })
                        .map(DriftEffect::fact_effect),
                ),
                ReservationDriftResult::Unchanged { .. }
                | ReservationDriftResult::PhaseStartObjectUnknown { .. } => {},
            }
        }
        fact_effects
            .into_iter()
            .filter_map(|fact_effect| match fact_effect {
                FactEffect::Stop(stop_cause) => Some(stop_cause),
                FactEffect::Notice => None,
            })
            .collect()
    }

    /// Return whether [`Self::scope_acquisition`] stops the run.
    pub(crate) const fn scope_acquisition_effect(&self) -> FactEffect {
        match self.scope_acquisition {
            DriftScopeAcquisition::RefusedToSecondRun { .. } => {
                FactEffect::Stop(StopCause::ScopeAcquisitionRefused)
            },
            DriftScopeAcquisition::Permitted => FactEffect::Notice,
        }
    }

    /// Return whether this report has a drift effect or unresolved attribution to render.
    pub(crate) fn has_reportable_effect(&self) -> bool {
        matches!(
            self.path_attribution,
            DriftPathAttributionOutcome::FirstTouchReserved { .. }
                | DriftPathAttributionOutcome::IncursionDetected { .. }
                | DriftPathAttributionOutcome::Ambiguous { .. }
        ) || self.results.iter().any(|reservation_drift_result| {
            !matches!(
                reservation_drift_result,
                ReservationDriftResult::Unchanged { .. }
            )
        })
    }

    /// Return whether a hook states this report to its session.
    ///
    /// The removal of an unchanged file needs no action, so a hook does not state it.
    pub(crate) fn has_hook_effect(&self) -> bool {
        self.has_reportable_effect()
            && !(matches!(
                self.path_attribution,
                DriftPathAttributionOutcome::NotNeeded
                    | DriftPathAttributionOutcome::Attributed { .. }
            ) && self
                .results
                .iter()
                .all(ReservationDriftResult::only_narrows))
    }

    /// Add the files that one reservation no longer holds to its result.
    pub(super) fn record_narrowing(
        &mut self,
        reservation_id: ReservationId,
        removed_scopes: ReservationScopeRemovalSet,
    ) {
        let Some(result) = self
            .results
            .iter_mut()
            .find(|result| result.reservation_id() == reservation_id)
        else {
            return;
        };
        let narrowed = DriftEffect::Narrowed { removed_scopes };
        match result {
            ReservationDriftResult::Changed { effects, .. } => effects.0.push(narrowed),
            ReservationDriftResult::Unchanged { .. } => {
                *result = ReservationDriftResult::Changed {
                    reservation_id,
                    effects: DriftEffectSet(vec![narrowed]),
                };
            },
            ReservationDriftResult::PhaseStartObjectUnknown { .. } => {},
        }
    }

    /// Return every reservation selected by this comparison.
    pub(crate) fn reservation_ids(&self) -> Vec<ReservationId> {
        self.results
            .iter()
            .map(ReservationDriftResult::reservation_id)
            .collect()
    }

    /// Return every foreign reservation that blocked classification, once each.
    pub(crate) fn blocking_reservation_ids(&self) -> WireOrderedReservationIds {
        let mut blocking = self
            .results
            .iter()
            .flat_map(ReservationDriftResult::blocking_reservation_ids)
            .collect::<Vec<_>>();
        if let DriftPathAttributionOutcome::IncursionDetected { conflicts, .. } =
            &self.path_attribution
        {
            blocking.extend(conflicts.iter().map(|conflict| conflict.reservation_id));
        }
        WireOrderedReservationIds::sorted_and_deduplicated(blocking)
    }
}

/// The outcome of attributing changed paths outside the acting run's reservations.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum DriftPathAttributionOutcome {
    /// This observation found no unclaimed path requiring attribution.
    NotNeeded,
    /// One reservation was selected for the widening attempt.
    Attributed {
        /// The only reservation permitted to receive unclaimed paths.
        reservation_id: ReservationId,
    },
    /// No reservation existed, so the post-write observation acquired one.
    #[serde(rename = "first_touch_claimed")]
    FirstTouchReserved {
        /// The complete reservation identity, baseline, and publication results.
        acquisition: ReservationAcquisition,
        /// The exact file scopes protected after the write.
        scopes:      ReservationScopeSet,
    },
    /// The write already happened in paths a foreign reservation held.
    #[serde(rename = "post_write_incursion")]
    IncursionDetected {
        /// The exact changed paths that could not be claimed after the write.
        paths:      UnattributedDriftPathSet,
        /// Every holder intersecting those changed paths.
        conflicts:  Vec<ReservationConflict>,
        /// Whether other paths from the same write received first-touch protection.
        protection: PostWriteFreePathProtection,
    },
    /// Several local reservations were candidates, so no widening was attempted.
    Ambiguous {
        /// Every active local reservation the caller may name explicitly.
        candidates: DriftAttributionCandidateSet,
        /// The exact paths left unassigned by this observation.
        paths:      UnattributedDriftPathSet,
    },
}

impl DriftPathAttributionOutcome {
    /// Return whether this outcome stops the run.
    pub(crate) const fn fact_effect(&self) -> FactEffect {
        match self {
            Self::IncursionDetected { .. } => FactEffect::Stop(StopCause::Incursion),
            Self::Ambiguous { .. } => FactEffect::Stop(StopCause::AttributionRequired),
            Self::NotNeeded | Self::Attributed { .. } | Self::FirstTouchReserved { .. } => {
                FactEffect::Notice
            },
        }
    }
}

/// The protection result for free paths observed alongside a post-write incursion.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum PostWriteFreePathProtection {
    /// Every observed path had a foreign holder, so no reservation changed.
    NotAcquired,
    /// The free subset is now protected by this first-touch reservation.
    Acquired {
        /// The complete reservation identity, baseline, and publication results.
        acquisition: ReservationAcquisition,
        /// The exact file scopes protected after the write.
        scopes:      ReservationScopeSet,
    },
}

/// The drift result for one selected reservation.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum ReservationDriftResult {
    /// The check found no new consequence for this reservation. A path that an earlier commit
    /// changed can still have no reservation. The message names such a path.
    Unchanged {
        /// The reservation compared with the observed paths.
        reservation_id: ReservationId,
    },
    /// Git could not read the phase-start object required for a safe comparison.
    PhaseStartObjectUnknown {
        /// The reservation whose baseline could not be read.
        reservation_id: ReservationId,
        /// The unreadable phase-start object.
        phase_start:    GitObjectId,
    },
    /// At least one durable or blocking consequence was found.
    Changed {
        /// The reservation receiving these consequences.
        reservation_id: ReservationId,
        /// Every distinct consequence for this reservation.
        effects:        DriftEffectSet,
    },
}

impl ReservationDriftResult {
    const fn reservation_id(&self) -> ReservationId {
        match self {
            Self::Unchanged { reservation_id }
            | Self::PhaseStartObjectUnknown { reservation_id, .. }
            | Self::Changed { reservation_id, .. } => *reservation_id,
        }
    }

    /// Return whether this result carries an effect that `matches_effect` accepts.
    pub(crate) fn has_effect(&self, matches_effect: impl Fn(&DriftEffect) -> bool) -> bool {
        match self {
            Self::Unchanged { .. } | Self::PhaseStartObjectUnknown { .. } => false,
            Self::Changed { effects, .. } => effects.as_slice().iter().any(matches_effect),
        }
    }

    /// Return whether nothing more than a removal of unchanged files happened.
    fn only_narrows(&self) -> bool {
        match self {
            Self::Unchanged { .. } => true,
            Self::PhaseStartObjectUnknown { .. } => false,
            Self::Changed { effects, .. } => effects
                .as_slice()
                .iter()
                .all(|effect| matches!(effect, DriftEffect::Narrowed { .. })),
        }
    }

    fn blocks(&self) -> bool {
        match self {
            Self::Unchanged { .. } => false,
            Self::PhaseStartObjectUnknown { .. } => true,
            Self::Changed { effects, .. } => effects.as_slice().iter().any(|drift_effect| {
                matches!(
                    drift_effect,
                    DriftEffect::Incursion { .. } | DriftEffect::Collision { .. }
                )
            }),
        }
    }

    fn blocking_reservation_ids(&self) -> Vec<ReservationId> {
        match self {
            Self::Unchanged { .. } | Self::PhaseStartObjectUnknown { .. } => Vec::new(),
            Self::Changed { effects, .. } => effects
                .as_slice()
                .iter()
                .flat_map(|drift_effect| match drift_effect {
                    DriftEffect::Incursion {
                        foreign_reservation_ids,
                        ..
                    }
                    | DriftEffect::Collision {
                        foreign_reservation_ids,
                        ..
                    } => foreign_reservation_ids.as_slice().to_vec(),
                    DriftEffect::Widened { .. } | DriftEffect::Narrowed { .. } => Vec::new(),
                })
                .collect(),
        }
    }
}

/// One non-empty consequence of classifying observed paths.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum DriftEffect {
    /// Unreserved file paths were added to the reservation.
    Widened {
        /// The exact complete scopes appended to the journal.
        added_scopes: ReservationScopeAdditionSet,
    },
    /// Files that a drift check added left the reservation, because they hold no work.
    Narrowed {
        /// The exact complete scopes removed in the journal.
        removed_scopes: ReservationScopeRemovalSet,
    },
    /// Writes entered paths held by foreign edit-blocking reservations.
    Incursion {
        /// The durable incident identity carried by the journal record.
        incident_id:             IncursionIncidentId,
        /// The foreign holders named by the incursion record.
        foreign_reservation_ids: ForeignReservationIdSet,
        /// The exact paths entered.
        paths:                   IncursionPathSet,
        /// The commits that introduced the entered paths this phase committed.
        ///
        /// Empty for an incursion carrying only working-tree changes, where the write
        /// that caused it is the one the reader just made.
        commits:                 Vec<IncursionCommit>,
    },
    /// A path that was initially unheld gained a blocker before the widening lock.
    Collision {
        /// The reservations that prevented the locked widening.
        foreign_reservation_ids: ForeignReservationIdSet,
        /// The paths that could not be widened.
        paths:                   CollisionPathSet,
    },
}

impl DriftEffect {
    /// Return whether this effect stops the run.
    pub(crate) const fn fact_effect(&self) -> FactEffect {
        match self {
            Self::Incursion { .. } => FactEffect::Stop(StopCause::Incursion),
            Self::Collision { .. } => FactEffect::Stop(StopCause::ScopeOverlap),
            Self::Widened { .. } | Self::Narrowed { .. } => FactEffect::Notice,
        }
    }
}

/// One commit in a reservation's phase range that introduced entered paths.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct IncursionCommit {
    /// The commit that introduced the paths below.
    pub(crate) commit:  GitObjectId,
    /// The commit's subject line.
    pub(crate) subject: String,
    /// Whether this phase wrote the commit or received it.
    pub(crate) origin:  IncursionCommitOrigin,
    /// The entered paths this commit introduced.
    pub(crate) paths:   Vec<ReservationScopePath>,
}

declare_wire_enum! {
    /// Where a commit behind an entered path came from.
    ///
    /// `trunk` in the wire name `already_on_trunk` means the reservation's integration target, or
    /// the repository trunk when that target ref is missing.
    #[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub(crate) enum IncursionCommitOrigin {
        /// The integration target does not carry the commit, so this phase authored it.
        PhaseAuthored => "phase_authored";
        /// The integration target already carried the commit, so the phase received it rather
        /// than wrote it.
        AlreadyOnTrunk => "already_on_trunk";
        /// The integration target could not be resolved, so the commit's origin was not decided.
        Unknown => "unknown";
    }
}

/// A non-empty set of consequences for one reservation.
#[derive(Clone, Debug, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(transparent)]
pub(crate) struct DriftEffectSet(#[schemars(length(min = 1))] Vec<DriftEffect>);

impl DriftEffectSet {
    /// Borrow the effects without weakening the non-empty construction boundary.
    pub(crate) fn as_slice(&self) -> &[DriftEffect] { &self.0 }

    /// Borrow the effects for in-place enrichment, which cannot empty the set.
    pub(super) fn as_mut_slice(&mut self) -> &mut [DriftEffect] { &mut self.0 }
}

impl TryFrom<Vec<DriftEffect>> for DriftEffectSet {
    type Error = EmptyDriftEffectSet;

    fn try_from(effects: Vec<DriftEffect>) -> Result<Self, Self::Error> {
        if effects.is_empty() {
            Err(EmptyDriftEffectSet)
        } else {
            Ok(Self(effects))
        }
    }
}

impl<'de> Deserialize<'de> for DriftEffectSet {
    fn deserialize<DeserializerType>(
        deserializer: DeserializerType,
    ) -> Result<Self, DeserializerType::Error>
    where
        DeserializerType: serde::Deserializer<'de>,
    {
        let effects = Vec::<DriftEffect>::deserialize(deserializer)?;
        Self::try_from(effects).map_err(serde::de::Error::custom)
    }
}

/// An error returned when a changed result contains no consequence.
#[derive(Debug)]
pub(crate) struct EmptyDriftEffectSet;

impl Display for EmptyDriftEffectSet {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("a changed drift result must contain at least one effect")
    }
}

impl Error for EmptyDriftEffectSet {}

macro_rules! nonempty_drift_set {
    ($name:ident, $item:ty, $error:ident, $documentation:literal, $message:literal) => {
        #[doc = $documentation]
        #[derive(Clone, Debug, Eq, JsonSchema, PartialEq, Serialize)]
        #[serde(transparent)]
        pub(crate) struct $name(#[schemars(length(min = 1))] Vec<$item>);

        impl $name {
            #[doc = concat!("Borrow the values in this `", stringify!($name), "`.")]
            pub(crate) fn as_slice(&self) -> &[$item] { &self.0 }
        }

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
                formatter.write_str($message)
            }
        }

        impl std::error::Error for $error {}
    };
}

nonempty_drift_set!(
    DriftAttributionCandidateSet,
    ReservationId,
    EmptyDriftAttributionCandidateSet,
    "The non-empty reservation candidates for one ambiguous widening attribution.",
    "an ambiguous widening attribution must name at least one reservation"
);
nonempty_drift_set!(
    UnattributedDriftPathSet,
    ReservationScopePath,
    EmptyUnattributedDriftPathSet,
    "The non-empty path set left unassigned by an ambiguous widening attribution.",
    "an ambiguous widening attribution must name at least one path"
);

#[cfg(test)]
#[expect(
    clippy::expect_used,
    clippy::panic,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use serde_json::Value;
    use serde_json::json;

    use super::DriftReport;
    use crate::alert::Alert;
    use crate::drift::DriftOutcome;
    use crate::output::OutputEnvelope;
    use crate::output::PostToolUseRendering;

    const INCUMBENT_RESERVATION_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1f";
    const INCUMBENT_RUN_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1e";
    const ISSUING_RUN_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a20";
    const PHASE_START: &str = "1111111111111111111111111111111111111111";
    const SUBJECT_RESERVATION_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a21";
    const WORKTREE_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1d";

    /// A refusal is the status even when a lower-ranked condition is also present.
    ///
    /// Both of those conditions name a remedy this same rule would refuse --- an ambiguous
    /// attribution says to rerun with `--reservation <id>`, an unreadable phase start says to
    /// rerun with `--full` --- so ranking either above the refusal hands a refused caller a
    /// command that cannot succeed. Neither combination arises from the claim path today,
    /// because the occupancy rule prevents the two presented runs from both holding `Active`
    /// reservations in one worktree, so the report is assembled directly: the ranking is the
    /// unit under test, not the ledger state that would have to produce it.
    ///
    /// `a_completed_but_refused_run_carries_its_own_status` in `tests/drift.rs` covers the
    /// other half: it drives a real refused run end to end, but passes under either ranking
    /// because its fixture attributes nothing. That one pins the status, this one the order.
    #[test]
    fn a_refusal_outranks_the_conditions_whose_remedies_it_would_refuse() {
        for (condition, report) in [
            (
                "ambiguous attribution",
                refused_report(&ambiguous_attribution(), &json!([])),
            ),
            (
                "unreadable phase start",
                refused_report(&json!({"status": "not_needed"}), &unreadable_phase_start()),
            ),
            (
                "both at once",
                refused_report(&ambiguous_attribution(), &unreadable_phase_start()),
            ),
        ] {
            let envelope = serde_json::to_value(OutputEnvelope::drift(DriftOutcome::Checked(
                Box::new(report),
            )))
            .expect("a drift envelope should serialize");
            assert_eq!(
                envelope["status"], "scope_acquisition_refused",
                "the refusal must outrank {condition}: {envelope}"
            );
        }
    }

    /// The same lower-ranked conditions still decide the status when nothing was refused.
    ///
    /// Without this the test above would pass against a status that ignored the report
    /// entirely, so it pins that the ranking reorders live answers rather than suppressing
    /// them.
    #[test]
    fn the_outranked_conditions_still_decide_a_permitted_run() {
        let attribution_only = permitted_report(&ambiguous_attribution(), &json!([]));
        let envelope = serde_json::to_value(OutputEnvelope::drift(DriftOutcome::Checked(
            Box::new(attribution_only),
        )))
        .expect("a drift envelope should serialize");
        assert_eq!(
            envelope["status"], "drift_attribution_required",
            "{envelope}"
        );

        let phase_start_only =
            permitted_report(&json!({"status": "not_needed"}), &unreadable_phase_start());
        let envelope = serde_json::to_value(OutputEnvelope::drift(DriftOutcome::Checked(
            Box::new(phase_start_only),
        )))
        .expect("a drift envelope should serialize");
        assert_eq!(envelope["status"], "object_unknown", "{envelope}");
    }

    /// Each line of a stop gives its own cause, and one line can give more than one.
    #[test]
    fn a_stop_gives_every_cause_of_its_report() {
        for (condition, report, causes) in [
            (
                "a post-write incursion",
                permitted_report(&post_write_incursion(), &json!([])),
                json!(["incursion"]),
            ),
            (
                "a post-write incursion of a refused run",
                refused_report(&post_write_incursion(), &json!([])),
                json!(["incursion", "scope_acquisition_refused"]),
            ),
            (
                "a collision",
                permitted_report(&json!({"status": "not_needed"}), &collision()),
                json!(["scope_overlap"]),
            ),
            (
                "an ambiguous attribution",
                permitted_report(&ambiguous_attribution(), &json!([])),
                json!(["attribution_required"]),
            ),
            (
                "a refusal alone",
                refused_report(&json!({"status": "not_needed"}), &json!([])),
                json!(["scope_acquisition_refused"]),
            ),
            (
                "a post-write incursion and a collision of a refused run",
                refused_report(&post_write_incursion(), &collision()),
                json!(["incursion", "scope_overlap", "scope_acquisition_refused"]),
            ),
        ] {
            assert_eq!(stop_causes(report, Vec::new()), causes, "{condition}");
        }
    }

    /// An alert joins the lines of a stop, but it is no cause of the stop.
    #[test]
    fn an_alert_or_a_notice_is_no_cause() {
        let not_needed = json!({"status": "not_needed"});
        for (condition, report, alerts, causes) in [
            (
                "a collision beside an alert",
                permitted_report(&not_needed, &collision()),
                vec![unavailable_protection()],
                json!(["scope_overlap"]),
            ),
            (
                "an alert alone",
                permitted_report(&not_needed, &json!([])),
                vec![unavailable_protection()],
                Value::Null,
            ),
            (
                "a widening",
                permitted_report(&not_needed, &widening()),
                Vec::new(),
                Value::Null,
            ),
            (
                "an unreadable phase start",
                permitted_report(&not_needed, &unreadable_phase_start()),
                Vec::new(),
                Value::Null,
            ),
        ] {
            assert_eq!(stop_causes(report, alerts), causes, "{condition}");
        }
    }

    /// When the hook cannot read the current incidents, the other causes of the report stay in the
    /// list.
    #[test]
    fn a_report_without_its_incursions_keeps_the_other_causes() {
        let envelope = drift_envelope(refused_report(
            &json!({"status": "not_needed"}),
            &collision(),
        ));
        assert_eq!(
            rendered_stop_causes(envelope.post_tool_use_rendering_without_live_incursions()),
            json!(["scope_overlap", "scope_acquisition_refused"])
        );
    }

    /// Read the causes of one answer. A notice has no causes and gives `null`.
    fn stop_causes(report: DriftReport, alerts: Vec<Alert>) -> Value {
        rendered_stop_causes(
            drift_envelope(report)
                .with_alerts(alerts)
                .post_tool_use_rendering()
                .expect("the report should have no undecided incursion"),
        )
    }

    fn rendered_stop_causes(rendering: PostToolUseRendering) -> Value {
        let PostToolUseRendering::Feedback { effect, .. } = rendering else {
            panic!("the report should give feedback");
        };
        serde_json::to_value(effect.stop_causes()).expect("the stop causes should serialize")
    }

    fn drift_envelope(report: DriftReport) -> OutputEnvelope {
        OutputEnvelope::drift(DriftOutcome::Checked(Box::new(report)))
    }

    fn unavailable_protection() -> Alert {
        Alert::MergeExtentUnavailable {
            reservation_id: SUBJECT_RESERVATION_ID
                .parse()
                .expect("the subject reservation id should parse"),
            failure:        "the holder folder moved".to_owned(),
        }
    }

    fn post_write_incursion() -> Value {
        json!({
            "status": "post_write_incursion",
            "paths": ["src/lib.rs"],
            "conflicts": [],
            "protection": {"status": "not_acquired"},
        })
    }

    fn collision() -> Value {
        changed(&json!({
            "kind": "collision",
            "foreign_reservation_ids": [INCUMBENT_RESERVATION_ID],
            "paths": ["src/lib.rs"],
        }))
    }

    fn widening() -> Value {
        changed(&json!({
            "kind": "widened",
            "added_scopes": [{"kind": "file", "path": "src/lib.rs"}],
        }))
    }

    fn changed(effect: &Value) -> Value {
        json!([{
            "status": "changed",
            "reservation_id": SUBJECT_RESERVATION_ID,
            "effects": [effect],
        }])
    }

    fn ambiguous_attribution() -> Value {
        json!({
            "status": "ambiguous",
            "candidates": [SUBJECT_RESERVATION_ID, INCUMBENT_RESERVATION_ID],
            "paths": ["src/lib.rs"],
        })
    }

    fn unreadable_phase_start() -> Value {
        json!([{
            "status": "phase_start_object_unknown",
            "reservation_id": SUBJECT_RESERVATION_ID,
            "phase_start": PHASE_START,
        }])
    }

    fn refused_report(path_attribution: &Value, results: &Value) -> DriftReport {
        report(
            path_attribution,
            results,
            &json!({
                "status": "refused_to_second_run",
                "rejection": {
                    "kind": "worktree_held_by_another_run",
                    "incumbent_coordination_run_id": INCUMBENT_RUN_ID,
                    "incumbent_reservation_id": INCUMBENT_RESERVATION_ID,
                    "issuing_coordination_run_id": ISSUING_RUN_ID,
                    "issuing_worktree_id": WORKTREE_ID,
                    "issuing_root": "/repo",
                    "recovery_actions": [{
                        "kind": "release_incumbent_reservation",
                        "argv": ["cargo-berth", "release", INCUMBENT_RESERVATION_ID, "--json"],
                        "cwd": "/repo",
                    }],
                },
            }),
        )
    }

    fn permitted_report(path_attribution: &Value, results: &Value) -> DriftReport {
        report(path_attribution, results, &json!({"status": "permitted"}))
    }

    fn report(path_attribution: &Value, results: &Value, scope_acquisition: &Value) -> DriftReport {
        serde_json::from_value(json!({
            "comparison": "cheap_delta",
            "widening": path_attribution,
            "results": results,
            "scope_acquisition": scope_acquisition,
        }))
        .expect("the drift report fixture should deserialize")
    }
}
