//! Durable scoped patch verdicts and the schedule that decides what to compare next.
//!
//! A scoped patch comparison is expensive, so its verdict is retained against the immutable
//! inputs that produced it: the proof subject revision and the target commit. When either
//! changes the retained verdict no longer applies. Alongside the verdicts sits a bounded
//! round-robin schedule recording which subject-and-target pairs have already been attempted,
//! so an unvisited target sorts ahead of a retried transient failure.

use std::collections::VecDeque;

use serde::Deserialize;
use serde::Deserializer;
use serde::Serialize;
use serde::de::Error as _;

use super::constants::SCOPED_PATCH_TARGET_RETENTION_LIMIT;
use super::constants::SUCCESSOR_SCOPED_PATCH_TARGET_RETENTION_LIMIT;
use super::lifecycle::IntegrationWitness;
use crate::ids::GitObjectId;
use crate::ids::ProjectionGeneration;

/// The proof rules used to produce a durable scoped patch verdict.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    Deserialize,
    Eq,
    Ord,
    PartialEq,
    PartialOrd,
    Serialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[schemars(rename = "scoped_patch_evaluator_version")]
pub(crate) enum ScopedPatchEvaluatorVersion {
    /// Records predating historical discovery and scoped-history contiguity.
    #[default]
    Legacy,
    /// Historical candidate certification and contiguity over protected-path changes.
    HistoricalCandidate,
}

/// The rules for the position of the protected work in the target history.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    Eq,
    Ord,
    PartialEq,
    PartialOrd,
    Deserialize,
    Serialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[schemars(rename = "scoped_patch_position_rules")]
pub(crate) enum ScopedPatchPositionRules {
    /// Count all target commits that touch the protected files.
    #[default]
    AllCommits,
    /// List scoped phase commits outside the target's first-parent line.
    /// Replay from the real merge base and each listed commit.
    /// Ignore shared history only if no replay changes a reserved file or finds a conflict.
    /// If copies remain separate, exclude omitted merges that brought no known copy.
    /// Require a known copy on the target and no change or conflict in any coverage replay.
    /// If the scoped target history has no patch copy, check the later parents of scoped merges.
    /// A phase merge has a later parent in the phase.
    /// The protected tip reaches that parent and the phase start does not.
    /// Count unmatched phase merges only if the position is unproven and coverage passes.
    /// No protected commit can remain unmatched.
    SharedHistory,
}

/// The proof rules in order of precedence for retained verdicts.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct ScopedPatchRules {
    pub(crate) evaluator_version: ScopedPatchEvaluatorVersion,
    pub(crate) position_rules:    ScopedPatchPositionRules,
}

impl ScopedPatchRules {
    pub(crate) const CURRENT: Self = Self {
        evaluator_version: ScopedPatchEvaluatorVersion::HistoricalCandidate,
        position_rules:    ScopedPatchPositionRules::SharedHistory,
    };
}

/// The version of the baseline, protected content, and scopes used by a scoped proof.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub(crate) struct IntegrationProofSubjectRevision(pub(super) u64);

impl IntegrationProofSubjectRevision {
    pub(super) const INITIAL: Self = Self(1);
}

declare_wire_enum! {
    /// A definitive content verdict produced by scoped patch equivalence.
    #[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub(crate) enum ScopedPatchEquivalenceVerdict {
        /// The target contains the protected scoped change.
        Integrated => "integrated";
        /// The target does not contain an outstanding protected scoped change.
        NotIntegrated => "not_integrated";
        /// The target no longer contains a previously integrated scoped change.
        TrunkRewritten => "trunk_rewritten";
    }
}

/// An immutable scoped patch result that can be reused under a later integration context.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DurableScopedPatchComparison {
    /// The target contains the protected scoped change.
    Equivalent,
    /// The target does not contain the protected scoped change.
    Different,
}

impl From<ScopedPatchEquivalenceVerdict> for DurableScopedPatchComparison {
    fn from(verdict: ScopedPatchEquivalenceVerdict) -> Self {
        match verdict {
            ScopedPatchEquivalenceVerdict::Integrated => Self::Equivalent,
            ScopedPatchEquivalenceVerdict::NotIntegrated
            | ScopedPatchEquivalenceVerdict::TrunkRewritten => Self::Different,
        }
    }
}

/// The certified location and evaluator rules accompanying a durable content verdict.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ScopedPatchVerdictEvidence {
    /// The definitive content verdict.
    pub(super) verdict: ScopedPatchEquivalenceVerdict,
    /// The integration location certified by an affirmative verdict.
    pub(super) witness: IntegrationWitness,
    /// The proof rules that produced this verdict.
    pub(super) rules:   ScopedPatchRules,
}

/// One definitive scoped patch verdict retained for an immutable target.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct RetainedScopedPatchTargetVerdict {
    subject:           IntegrationProofSubjectRevision,
    target:            GitObjectId,
    verdict:           ScopedPatchEquivalenceVerdict,
    witness:           IntegrationWitness,
    evaluator_version: ScopedPatchEvaluatorVersion,
    #[serde(default, skip_serializing_if = "is_default")]
    position_rules:    ScopedPatchPositionRules,
}

impl RetainedScopedPatchTargetVerdict {
    const fn rules(&self) -> ScopedPatchRules {
        ScopedPatchRules {
            evaluator_version: self.evaluator_version,
            position_rules:    self.position_rules,
        }
    }
}

/// Durable scoped patch verdicts retained for the most recently recorded reconciliation targets.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub(crate) struct RetainedScopedPatchTargetVerdicts {
    #[serde(deserialize_with = "bounded_entries::<_, _, SCOPED_PATCH_TARGET_RETENTION_LIMIT>")]
    entries: VecDeque<RetainedScopedPatchTargetVerdict>,
}

/// Whether a retained scoped patch verdict applies to one requested subject and target.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ScopedPatchTargetVerdictAvailability {
    /// The stored subject and target match the request.
    Hit {
        /// The durable content comparison against the evaluated target.
        comparison: DurableScopedPatchComparison,
        /// The commit witnessing integration when the comparison is equivalent.
        witness:    IntegrationWitness,
    },
    /// No stored verdict applies to the request.
    Miss,
}

declare_wire_enum! {
    /// A definitive successor-incorporation verdict produced by scoped patch equivalence.
    #[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub(crate) enum SuccessorScopedPatchEquivalenceVerdict {
        /// The successor head contains the predecessor's protected scoped change.
        Equivalent => "equivalent";
        /// The successor head does not contain the predecessor's protected scoped change.
        Different => "different";
    }
}

/// The successor verdict and the rules that produced it.
pub(super) struct SuccessorScopedPatchVerdictEvidence {
    pub(super) verdict: SuccessorScopedPatchEquivalenceVerdict,
    pub(super) rules:   ScopedPatchRules,
}

/// One definitive successor-incorporation verdict retained for an immutable head.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct RetainedSuccessorScopedPatchTargetVerdict {
    subject:           IntegrationProofSubjectRevision,
    successor_head:    GitObjectId,
    verdict:           SuccessorScopedPatchEquivalenceVerdict,
    evaluator_version: ScopedPatchEvaluatorVersion,
    #[serde(default, skip_serializing_if = "is_default")]
    position_rules:    ScopedPatchPositionRules,
}

impl RetainedSuccessorScopedPatchTargetVerdict {
    const fn rules(&self) -> ScopedPatchRules {
        ScopedPatchRules {
            evaluator_version: self.evaluator_version,
            position_rules:    self.position_rules,
        }
    }
}

/// Durable scoped patch verdicts retained for recently observed successor heads.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub(crate) struct RetainedSuccessorScopedPatchTargetVerdicts {
    #[serde(
        deserialize_with = "bounded_entries::<_, _, SUCCESSOR_SCOPED_PATCH_TARGET_RETENTION_LIMIT>"
    )]
    entries: VecDeque<RetainedSuccessorScopedPatchTargetVerdict>,
}

/// Whether a retained successor-incorporation verdict applies to one proof subject and head.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SuccessorScopedPatchTargetVerdictAvailability {
    /// The stored proof subject and successor head match the request.
    Hit(SuccessorScopedPatchEquivalenceVerdict),
    /// No stored successor-incorporation verdict applies to the request.
    Miss,
}

/// The scheduling order for scoped comparisons without a retained verdict at one trunk target.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum ScopedPatchEvaluationPriority {
    /// This proof subject has not been compared with the target.
    NotAttempted,
    /// This generation last compared the proof subject with the target.
    LastAttemptedAt(ProjectionGeneration),
}

/// One comparison attempt retained for target-specific round-robin scheduling.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct ScopedPatchComparisonAttempt {
    subject:    IntegrationProofSubjectRevision,
    target:     GitObjectId,
    generation: ProjectionGeneration,
}

/// The bounded evaluation schedule for the most recently recorded reconciliation targets.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub(super) struct ScopedPatchTargetEvaluationSchedule {
    #[serde(deserialize_with = "bounded_entries::<_, _, SCOPED_PATCH_TARGET_RETENTION_LIMIT>")]
    entries: VecDeque<ScopedPatchComparisonAttempt>,
}

impl ScopedPatchTargetEvaluationSchedule {
    pub(super) fn priority(
        &self,
        subject: IntegrationProofSubjectRevision,
        target: &GitObjectId,
    ) -> ScopedPatchEvaluationPriority {
        for attempt in &self.entries {
            if attempt.subject == subject && attempt.target == *target {
                return ScopedPatchEvaluationPriority::LastAttemptedAt(attempt.generation);
            }
        }
        ScopedPatchEvaluationPriority::NotAttempted
    }

    pub(super) fn record(
        &mut self,
        subject: IntegrationProofSubjectRevision,
        target: &GitObjectId,
        generation: ProjectionGeneration,
    ) {
        self.entries
            .retain(|attempt| attempt.subject != subject || attempt.target != *target);
        if self.entries.len() == SCOPED_PATCH_TARGET_RETENTION_LIMIT {
            std::mem::drop(self.entries.pop_front());
        }
        self.entries.push_back(ScopedPatchComparisonAttempt {
            subject,
            target: target.clone(),
            generation,
        });
    }
}

/// Attempt generations for recent successor heads under the current proof subject.
///
/// The retention limit matches the retained successor verdict limit, so an unvisited retained
/// head sorts ahead of retried transient failures. Recording a new proof subject removes every
/// superseded subject before applying that limit.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub(super) struct SuccessorScopedPatchTargetEvaluationSchedule {
    #[serde(
        deserialize_with = "bounded_entries::<_, _, SUCCESSOR_SCOPED_PATCH_TARGET_RETENTION_LIMIT>"
    )]
    entries: VecDeque<ScopedPatchComparisonAttempt>,
}

impl SuccessorScopedPatchTargetEvaluationSchedule {
    pub(super) fn priority(
        &self,
        subject: IntegrationProofSubjectRevision,
        successor_head: &GitObjectId,
    ) -> ScopedPatchEvaluationPriority {
        for attempt in &self.entries {
            if attempt.subject == subject && attempt.target == *successor_head {
                return ScopedPatchEvaluationPriority::LastAttemptedAt(attempt.generation);
            }
        }
        ScopedPatchEvaluationPriority::NotAttempted
    }

    pub(super) fn record(
        &mut self,
        subject: IntegrationProofSubjectRevision,
        successor_head: &GitObjectId,
        generation: ProjectionGeneration,
    ) {
        self.entries
            .retain(|attempt| attempt.subject == subject && attempt.target != *successor_head);
        if self.entries.len() == SUCCESSOR_SCOPED_PATCH_TARGET_RETENTION_LIMIT {
            std::mem::drop(self.entries.pop_front());
        }
        self.entries.push_back(ScopedPatchComparisonAttempt {
            subject,
            target: successor_head.clone(),
            generation,
        });
    }
}

impl RetainedScopedPatchTargetVerdicts {
    /// Look up a verdict only when both immutable proof inputs match.
    pub(crate) fn lookup(
        &self,
        subject: IntegrationProofSubjectRevision,
        target: &GitObjectId,
    ) -> ScopedPatchTargetVerdictAvailability {
        for entry in &self.entries {
            if entry.subject == subject
                && entry.target == *target
                && (entry.verdict == ScopedPatchEquivalenceVerdict::Integrated
                    || entry.rules() == ScopedPatchRules::CURRENT)
            {
                return ScopedPatchTargetVerdictAvailability::Hit {
                    comparison: entry.verdict.into(),
                    witness:    entry.witness.clone(),
                };
            }
        }
        ScopedPatchTargetVerdictAvailability::Miss
    }

    pub(super) fn record(
        &mut self,
        subject: IntegrationProofSubjectRevision,
        target: &GitObjectId,
        evidence: &ScopedPatchVerdictEvidence,
    ) {
        if self.entries.iter().any(|entry| {
            entry.subject == subject && entry.target == *target && entry.rules() > evidence.rules
        }) {
            return;
        }
        self.entries
            .retain(|entry| entry.subject != subject || entry.target != *target);
        if self.entries.len() == SCOPED_PATCH_TARGET_RETENTION_LIMIT {
            std::mem::drop(self.entries.pop_front());
        }
        self.entries.push_back(RetainedScopedPatchTargetVerdict {
            subject,
            target: target.clone(),
            verdict: evidence.verdict,
            witness: evidence.witness.clone(),
            evaluator_version: evidence.rules.evaluator_version,
            position_rules: evidence.rules.position_rules,
        });
    }
}

impl RetainedSuccessorScopedPatchTargetVerdicts {
    /// Look up a verdict only when both immutable successor-proof inputs match.
    pub(crate) fn lookup(
        &self,
        subject: IntegrationProofSubjectRevision,
        successor_head: &GitObjectId,
    ) -> SuccessorScopedPatchTargetVerdictAvailability {
        for entry in &self.entries {
            if entry.subject == subject
                && entry.successor_head == *successor_head
                && (entry.verdict == SuccessorScopedPatchEquivalenceVerdict::Equivalent
                    || entry.rules() == ScopedPatchRules::CURRENT)
            {
                return SuccessorScopedPatchTargetVerdictAvailability::Hit(entry.verdict);
            }
        }
        SuccessorScopedPatchTargetVerdictAvailability::Miss
    }

    pub(super) fn record(
        &mut self,
        subject: IntegrationProofSubjectRevision,
        successor_head: &GitObjectId,
        evidence: &SuccessorScopedPatchVerdictEvidence,
    ) {
        if self.entries.iter().any(|entry| {
            entry.subject == subject
                && entry.successor_head == *successor_head
                && entry.rules() > evidence.rules
        }) {
            return;
        }
        self.entries
            .retain(|entry| entry.subject != subject || entry.successor_head != *successor_head);
        if self.entries.len() == SUCCESSOR_SCOPED_PATCH_TARGET_RETENTION_LIMIT {
            std::mem::drop(self.entries.pop_front());
        }
        self.entries
            .push_back(RetainedSuccessorScopedPatchTargetVerdict {
                subject,
                successor_head: successor_head.clone(),
                verdict: evidence.verdict,
                evaluator_version: evidence.rules.evaluator_version,
                position_rules: evidence.rules.position_rules,
            });
    }
}

pub(crate) fn is_default<T: Default + PartialEq>(value: &T) -> bool { *value == T::default() }

/// Decode retained entries, refusing more than `LIMIT`: `record` evicts only at the limit, so a
/// longer sequence would never shrink.
fn bounded_entries<'de, DeserializerType, Entry, const LIMIT: usize>(
    deserializer: DeserializerType,
) -> Result<VecDeque<Entry>, DeserializerType::Error>
where
    DeserializerType: Deserializer<'de>,
    Entry: Deserialize<'de>,
{
    let entries = VecDeque::<Entry>::deserialize(deserializer)?;
    if entries.len() > LIMIT {
        return Err(DeserializerType::Error::invalid_length(
            entries.len(),
            &format!("at most {LIMIT} retained entries").as_str(),
        ));
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::IntegrationProofSubjectRevision;
    use super::SUCCESSOR_SCOPED_PATCH_TARGET_RETENTION_LIMIT;
    use super::ScopedPatchEvaluationPriority;
    use super::SuccessorScopedPatchTargetEvaluationSchedule;
    use crate::ids::GitObjectId;
    use crate::ids::ProjectionGeneration;

    const TRUNK_OID: &str = "1111111111111111111111111111111111111111";

    #[test]
    fn successor_scoped_patch_schedule_retains_only_bounded_current_subject_heads()
    -> Result<(), Box<dyn std::error::Error>> {
        let superseded_subject = IntegrationProofSubjectRevision::INITIAL;
        let current_subject = IntegrationProofSubjectRevision(2);
        let superseded_head = TRUNK_OID.parse::<GitObjectId>()?;
        let generation = ProjectionGeneration::from(3);
        let mut evaluation_schedule = SuccessorScopedPatchTargetEvaluationSchedule::default();
        evaluation_schedule.record(superseded_subject, &superseded_head, generation);

        for successor_number in 1..=SUCCESSOR_SCOPED_PATCH_TARGET_RETENTION_LIMIT + 1 {
            let successor_head = format!("{successor_number:040x}").parse::<GitObjectId>()?;
            evaluation_schedule.record(current_subject, &successor_head, generation);
        }

        let evicted_head = format!("{:040x}", 1).parse::<GitObjectId>()?;
        let oldest_retained_head = format!("{:040x}", 2).parse::<GitObjectId>()?;
        assert_eq!(
            evaluation_schedule.entries.len(),
            SUCCESSOR_SCOPED_PATCH_TARGET_RETENTION_LIMIT
        );
        assert_eq!(
            evaluation_schedule.priority(superseded_subject, &superseded_head),
            ScopedPatchEvaluationPriority::NotAttempted
        );
        assert_eq!(
            evaluation_schedule.priority(current_subject, &evicted_head),
            ScopedPatchEvaluationPriority::NotAttempted
        );
        assert_eq!(
            evaluation_schedule.priority(current_subject, &oldest_retained_head),
            ScopedPatchEvaluationPriority::LastAttemptedAt(generation)
        );
        Ok(())
    }

    #[test]
    fn retained_entries_decode_only_up_to_the_retention_limit()
    -> Result<(), Box<dyn std::error::Error>> {
        let subject = IntegrationProofSubjectRevision::INITIAL;
        let generation = ProjectionGeneration::from(3);
        let mut evaluation_schedule = SuccessorScopedPatchTargetEvaluationSchedule::default();
        for successor_number in 1..=SUCCESSOR_SCOPED_PATCH_TARGET_RETENTION_LIMIT {
            let successor_head = format!("{successor_number:040x}").parse::<GitObjectId>()?;
            evaluation_schedule.record(subject, &successor_head, generation);
        }
        let mut encoded = serde_json::to_value(&evaluation_schedule)?;
        assert_eq!(
            serde_json::from_value::<SuccessorScopedPatchTargetEvaluationSchedule>(
                encoded.clone()
            )?,
            evaluation_schedule
        );

        let Value::Array(entries) = &mut encoded else {
            return Err("a schedule encodes as its entries".into());
        };
        let first_entry = entries.first().cloned().ok_or("the schedule is full")?;
        entries.push(first_entry);
        assert!(
            serde_json::from_value::<SuccessorScopedPatchTargetEvaluationSchedule>(encoded)
                .is_err(),
            "one entry past the retention limit is refused"
        );
        Ok(())
    }
}
