//! Test whether a newer judgment read a decision finding's current inputs.

use rusqlite::Connection;

use super::comparison::InputComparison;
use super::comparison::JudgmentComparison;
use super::ledger::CoverageLedger;
use super::ledger::Verdict;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::ledger_read::decisions::DecisionFinding;
use crate::ledger_read::decisions::JudgmentObservation;
use crate::queue::request::QueueError;
use crate::rule_snapshot::RuleSnapshot;
use crate::site_ledger::InputScope;
use crate::sites::Rule;
use crate::sites::RuleInputScope;
use crate::sites::Tier;

pub(crate) enum NewerJudgment {
    Settled(i64),
    NotJudgedAgain,
}

pub(crate) struct SupersedingJudgments<'a> {
    ledger: CoverageLedger<'a>,
    inputs: InputComparison,
}

impl<'a> SupersedingJudgments<'a> {
    pub(crate) fn read(connection: &'a Connection, tip: &str) -> Result<Self, QueueError> {
        Ok(Self {
            ledger: CoverageLedger::read(connection, tip)?,
            inputs: InputComparison::default(),
        })
    }

    pub(crate) fn judge(
        &mut self,
        source: &mut FindingSource<'_>,
        pins: &RuleSnapshot,
        finding: &DecisionFinding,
        rule: &Rule,
    ) -> Result<NewerJudgment, QueueError> {
        let JudgmentObservation::RecordedAt(observed_at) = &finding.observation else {
            return Ok(NewerJudgment::NotJudgedAgain);
        };
        let commit = self.ledger.sync.commit.clone();
        let tip = source.tip(&commit)?;
        let manifest =
            rule.policy.tier == Tier::D && rule.policy.input_scope == RuleInputScope::Manifest;
        let path = if manifest {
            tip.crate_of(&finding.path)
        } else {
            &finding.path
        };
        let rows = self.ledger.judgments(&finding.rule, path)?;
        let mut candidate = None;
        let mut holders = Vec::new();
        for row in &rows {
            if !pins.same_history(&finding.rule, &row.pin, &finding.rule_blob)? {
                continue;
            }
            if row.ticket == finding.ticket {
                holders.push(&row.fingerprint);
            }
            if candidate.is_none()
                && row.verdict != Verdict::Removed
                && &row.recorded_at > observed_at
            {
                candidate = Some(row);
            }
        }
        let Some(row) = candidate.filter(|row| row.ticket != finding.ticket) else {
            return Ok(NewerJudgment::NotJudgedAgain);
        };
        if holders.contains(&&row.fingerprint)
            || holders.is_empty() && finding.followed_at.is_empty()
        {
            return Ok(NewerJudgment::NotJudgedAgain);
        }
        let CommitResolution::Resolved(historical) = source.resolve_commit(&row.commit)?.clone()
        else {
            return Ok(NewerJudgment::NotJudgedAgain);
        };
        if !source.is_ancestor(&historical, &commit)? {
            return Ok(NewerJudgment::NotJudgedAgain);
        }
        let scope = match (rule.policy.tier, rule.policy.input_scope) {
            (Tier::D, RuleInputScope::File) if path == tip.crate_of(path) => InputScope::Crate,
            (Tier::D, scope)
                if path
                    .rsplit_once('.')
                    .is_some_and(|(_, extension)| extension == "rs")
                    && scope != RuleInputScope::Manifest =>
            {
                InputScope::Module
            },
            (_, scope) => scope.into(),
        };
        let comparison = JudgmentComparison {
            judgment: row,
            historical_commit: &historical,
            covered_commit: &commit,
            tip: &tip,
            scope,
            family: rule.policy.family,
        };
        Ok(if self.inputs.matches(source, path, comparison)? {
            NewerJudgment::Settled(row.id)
        } else {
            NewerJudgment::NotJudgedAgain
        })
    }
}
