//! Prove which open findings a rule change or newer judgment supersedes.

use std::collections::HashMap;
use std::collections::HashSet;
use std::error::Error;
use std::path::Path;

use rusqlite::Connection;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;

use super::request::FindingFailure;
use super::request::ObservedLedger;
use crate::constants::UNCOVERED;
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
use crate::stage_times;
use crate::stage_times::Stage;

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
    #[serde(skip)]
    build_ticket: String,
    finding_id:   String,
    reason:       WithdrawalReason,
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
        let mut source = Some(FindingSource::open(repo)?);
        LedgerSnapshot::read_projection(ledger, |connection| {
            let pins =
                RuleSnapshot::from_catalog(&catalog, &ledger_read::historical_pins(connection)?);
            Self::prove(connection, repo, &mut source, &catalog, &pins)
        })
    }

    fn prove<'a>(
        connection: &Connection,
        repo: &'a Path,
        source: &mut Option<FindingSource<'a>>,
        catalog: &Catalog,
        pins: &RuleSnapshot,
    ) -> Result<Self, FindingFailure> {
        let synced_tip = match StoredSync::read(connection)? {
            StoredSync::Present { tip, .. } => FindingSync::Recorded(tip),
            StoredSync::Absent => FindingSync::NoSync,
        };
        let candidates = candidate_pins(connection, catalog, pins, &synced_tip)?;
        let findings = DecisionRows::read_for_withdrawal(connection, &candidates)?.findings;
        let mut judgments = None;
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
                let FindingSync::Recorded(tip) = &reply.observed.synced_tip else {
                    continue;
                };
                let reader = match &mut judgments {
                    Some(reader) => reader,
                    slot @ None => slot.insert(SupersedingJudgments::read(connection, tip)?),
                };
                let source = match &mut *source {
                    Some(source) => source,
                    slot @ None => slot.insert(FindingSource::open(repo)?),
                };
                let NewerJudgment::Settled(judgment) =
                    reader.judge(source, pins, &finding, rule)?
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
            build_ticket: finding.build_ticket.clone(),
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

pub(crate) fn withdrawal_plan(db: &Connection, repo: &Path) -> Result<Value, Box<dyn Error>> {
    let catalog = Catalog::read(repo)?;
    let mut history = ledger_read::historical_pins(db)?;
    let mut tickets = Vec::new();
    let mut statement = db.prepare(
        "SELECT id,rule_blobs,unit,branch FROM tickets WHERE state IN ('queued','assigned') ORDER BY id",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let rules: HashMap<String, String> = serde_json::from_str(&row.get::<_, String>(1)?)?;
        for (rule, pin) in &rules {
            history
                .entry(rule_snapshot::base_rule(rule).to_owned())
                .or_default()
                .push(pin.clone());
        }
        tickets.push((
            row.get::<_, String>(0)?,
            rules,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ));
    }
    let mut generations = Vec::new();
    let mut statement =
        db.prepare("SELECT rule,rule_blob,generation FROM rule_generations ORDER BY rule")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let rule: String = row.get(0)?;
        let pin: String = row.get(1)?;
        if !pin.is_empty() {
            history.entry(rule.clone()).or_default().push(pin.clone());
        }
        generations.push((rule, pin, row.get::<_, i64>(2)?));
    }
    for pins in history.values_mut() {
        pins.sort_unstable();
        pins.dedup();
    }
    let pins = RuleSnapshot::from_catalog(&catalog, &history);
    let proof = stage_times::during!(Stage::Selection, || WithdrawalReply::prove(
        db, repo, &mut None, &catalog, &pins
    ))?;
    let mut obsolete = HashSet::new();
    for item in &proof.withdrawn {
        if matches!(item.reason, WithdrawalReason::RuleBodyChanged { .. }) {
            obsolete.insert(item.build_ticket.clone());
        }
    }
    let mut cancelled = Vec::new();
    let mut owners = HashMap::new();
    for (id, rules, unit, branch) in tickets {
        for (rule, pin) in rules {
            if catalog.rule(rule_snapshot::base_rule(&rule)).is_ok()
                && !pins.current_text_matches(&rule, &pin)?
            {
                obsolete.insert(id.clone());
                break;
            }
        }
        if obsolete.contains(&id) {
            if !branch.is_empty() {
                owners.insert(id.clone(), unit);
            }
            cancelled.push(id);
        }
    }
    let mut changes = Vec::new();
    let mut previous = HashMap::new();
    let mut judgments = db.prepare("SELECT id,rule_blob FROM active_judgments WHERE rule IN (?,?) AND verdict!='removed' ORDER BY id")?;
    for (rule, pin, generation) in generations {
        let definition = catalog.rule(&rule).ok();
        if definition.is_none() && pin.is_empty()
            || !pin.is_empty() && pins.current_text_matches(&rule, &pin)?
        {
            continue;
        }
        let mut fresh = Vec::new();
        if definition.is_some() {
            let mut candidates = judgments.query([&rule, &format!("{rule}{UNCOVERED}")])?;
            while let Some(row) = candidates.next()? {
                if pins.current_text_matches(&rule, &row.get::<_, String>(1)?)? {
                    fresh.push(row.get::<_, i64>(0)?);
                }
            }
        }
        previous.insert(rule.clone(), pin);
        changes.push(json!({"rule":rule,"generation":generation,"current_blob":definition.map_or("",|entry|entry.pin.as_str()),"fresh_judgments":fresh}));
    }
    let mut reply = serde_json::to_value(proof)?;
    reply["previous_blobs"] = json!(previous);
    reply["rule_pins"] = json!(
        catalog
            .rules()
            .map(|rule| (&rule.id, &rule.pin))
            .collect::<HashMap<_, _>>()
    );
    reply["cancelled"] = json!(cancelled);
    reply["drop_owners"] = json!(owners);
    reply["generations"] = Value::Array(changes);
    Ok(reply)
}
