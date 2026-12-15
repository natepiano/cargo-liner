//! Prove which open findings a rule change or newer judgment supersedes.

use std::path::Path;

use rusqlite::Connection;
use serde::Serialize;

use super::request::FindingFailure;
use super::request::ObservedLedger;
use crate::coverage::NewerJudgment;
use crate::coverage::SupersedingJudgment;
use crate::coverage::SupersedingJudgments;
use crate::finding_source::FindingSource;
use crate::ledger_read;
use crate::ledger_read::FindingSync;
use crate::ledger_read::LedgerReadFailure;
use crate::ledger_read::LedgerRevision;
use crate::ledger_read::LedgerSnapshot;
use crate::ledger_read::StoredSync;
use crate::ledger_read::decisions::DecisionFinding;
use crate::ledger_read::decisions::DecisionRows;
use crate::ledger_read::tickets::TicketState;
use crate::rule_snapshot;
use crate::rule_snapshot::RuleSnapshot;
use crate::sites::Catalog;
use crate::sites::RuleInputScope;
use crate::sites::Tier;

pub(super) const FINDING_WITHDRAW_FLAG: &str = "--withdraw";
const WITHDRAWAL_REPLY_SCHEMA: u32 = 1;

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum WithdrawalReason {
    RuleBodyChanged { rule_blob: String },
    SupersedingJudgment(SupersedingJudgment),
}

impl WithdrawalReason {
    const fn keeps_build(&self, state: TicketState) -> bool {
        match self {
            Self::RuleBodyChanged { .. } => {
                matches!(state, TicketState::Checkpointed | TicketState::Merged)
            },
            Self::SupersedingJudgment(_) => !matches!(state, TicketState::Dropped),
        }
    }
}

#[derive(Serialize)]
struct WithdrawnFinding {
    finding_id: String,
    reason:     WithdrawalReason,
}

#[derive(Serialize)]
struct KeptForBuild {
    #[serde(flatten)]
    superseded: WithdrawnFinding,
    ticket:     String,
}

#[derive(Serialize)]
pub(super) struct WithdrawalReply {
    schema:    u32,
    observed:  ObservedLedger,
    withdrawn: Vec<WithdrawnFinding>,
    kept:      Vec<KeptForBuild>,
}

impl WithdrawalReply {
    pub(super) fn read(repo: &Path, ledger: &Path) -> Result<Self, FindingFailure> {
        let catalog = Catalog::read(repo)?;
        let mut source = FindingSource::open(repo)?;
        LedgerSnapshot::read_projection(ledger, |connection| {
            Self::prove(connection, &mut source, &catalog)
        })
    }

    fn prove(
        connection: &Connection,
        source: &mut FindingSource<'_>,
        catalog: &Catalog,
    ) -> Result<Self, FindingFailure> {
        let synced_tip = match StoredSync::read(connection)? {
            StoredSync::Present { tip, .. } => FindingSync::Recorded(tip),
            StoredSync::Absent => FindingSync::NoSync,
        };
        let pins = RuleSnapshot::from_catalog(catalog, &ledger_read::historical_pins(connection)?);
        let candidates = candidate_pins(connection, catalog, &pins, &synced_tip)?;
        let findings = DecisionRows::read_for_withdrawal(connection, &candidates)?.findings;
        let mut judgments = match &synced_tip {
            FindingSync::Recorded(tip) => Some(SupersedingJudgments::read(connection, tip)?),
            FindingSync::NoSync => None,
        };
        let mut reply = Self {
            schema:    WITHDRAWAL_REPLY_SCHEMA,
            observed:  ObservedLedger {
                synced_tip,
                ledger_revision: LedgerRevision::read(connection)?,
            },
            withdrawn: Vec::new(),
            kept:      Vec::new(),
        };
        for finding in findings {
            let rule = catalog.rule(rule_snapshot::base_rule(&finding.rule))?;
            let reason = if pins.current_text_matches(&finding.rule, &finding.rule_blob)? {
                let Some(reader) = judgments.as_mut() else {
                    continue;
                };
                let NewerJudgment::Settled(judgment) =
                    reader.judge(source, &pins, &finding, rule)?
                else {
                    continue;
                };
                WithdrawalReason::SupersedingJudgment(judgment)
            } else {
                WithdrawalReason::RuleBodyChanged {
                    rule_blob: rule.pin.clone(),
                }
            };
            reply.add(connection, finding, reason)?;
        }
        Ok(reply)
    }

    fn add(
        &mut self,
        connection: &Connection,
        finding: DecisionFinding,
        reason: WithdrawalReason,
    ) -> Result<(), LedgerReadFailure> {
        let superseded = WithdrawnFinding {
            finding_id: finding.id,
            reason,
        };
        if !finding.build_ticket.is_empty()
            && superseded
                .reason
                .keeps_build(TicketState::read(connection, &finding.build_ticket)?)
        {
            self.kept.push(KeptForBuild {
                superseded,
                ticket: finding.build_ticket,
            });
        } else {
            self.withdrawn.push(superseded);
        }
        Ok(())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum WithdrawalPin {
    Changed,
    File,
    Manifest,
}

fn candidate_pins(
    connection: &Connection,
    catalog: &Catalog,
    pins: &RuleSnapshot,
    sync: &FindingSync,
) -> Result<String, FindingFailure> {
    let mut statement = connection
        .prepare(
            "SELECT DISTINCT rule,rule_blob FROM held_findings WHERE state IN ('unfiled','filed')",
        )
        .map_err(LedgerReadFailure::from)?;
    let mut rows = statement.query([]).map_err(LedgerReadFailure::from)?;
    let mut candidates = Vec::new();
    while let Some(row) = rows.next().map_err(LedgerReadFailure::from)? {
        let name: String = row.get("rule").map_err(LedgerReadFailure::from)?;
        let blob: String = row.get("rule_blob").map_err(LedgerReadFailure::from)?;
        let Ok(rule) = catalog.rule(rule_snapshot::base_rule(&name)) else {
            continue;
        };
        let pin = match (pins.current_text_matches(&name, &blob)?, sync) {
            (false, _) => WithdrawalPin::Changed,
            (true, FindingSync::NoSync) => continue,
            (true, FindingSync::Recorded(_))
                if rule.policy.tier == Tier::D
                    && rule.policy.input_scope == RuleInputScope::Manifest =>
            {
                WithdrawalPin::Manifest
            },
            (true, FindingSync::Recorded(_)) => WithdrawalPin::File,
        };
        candidates.push((name, blob, pin));
    }
    Ok(serde_json::to_string(&candidates)?)
}
