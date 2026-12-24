//! Plan a shared checkpoint or a release of named findings.

use std::collections::BTreeMap;
use std::collections::HashSet;
use std::error::Error;
use std::path::Path;
use std::path::PathBuf;

use rusqlite::Connection;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;

use super::edits::Disposition;
use super::reads::LedgerChanged;
use super::yield_path;
use crate::binding::NameChangePolicy;
use crate::binding::SingleNameChange;
use crate::finding::FindingRequest;
use crate::finding_source::FindingSource;
use crate::queue::proposals::ProposalSource;
use crate::rule_snapshot;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Person {
    id:        String,
    findings:  Vec<String>,
    by:        String,
    reason:    String,
    policy:    Option<PathBuf>,
    #[serde(default)]
    proposals: ProposalSource,
}

impl Person {
    pub(super) fn release(self) -> Result<Release, Box<dyn Error>> {
        if self.by.trim().is_empty() || self.reason.trim().is_empty() {
            return Err("ticket refuse requires a non-empty --by and --reason".into());
        }
        if self.findings.is_empty() {
            return Err("ticket refuse requires at least one finding".into());
        }
        let entries = self
            .findings
            .into_iter()
            .map(|identity| Entry {
                identity,
                reason: self.reason.clone(),
                disposition: None,
            })
            .collect();
        Ok(Release {
            id: self.id,
            entries,
            policy: self.policy,
            keep_decisions: false,
            proposals: self.proposals,
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    identity:    String,
    reason:      String,
    disposition: Option<Disposition>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Release {
    id:             String,
    entries:        Vec<Entry>,
    #[serde(default)]
    keep_decisions: bool,
    policy:         Option<PathBuf>,
    #[serde(default)]
    proposals:      ProposalSource,
}

impl Release {
    fn remove_recorded(&mut self, db: &Connection) -> Result<Vec<Value>, rusqlite::Error> {
        let mut statement = db.prepare(
            "SELECT finding_id,reason,at FROM bulk_refusals WHERE ticket=? ORDER BY finding_id",
        )?;
        let mut rows = statement.query([&self.id])?;
        let mut recorded = Vec::new();
        let mut seen = HashSet::new();
        while let Some(row) = rows.next()? {
            let identity: String = row.get(0)?;
            recorded.push(json!({"finding_id":identity,"ticket":self.id,
                "reason":row.get::<_,String>(1)?,"at":row.get::<_,String>(2)?}));
            seen.insert(identity);
        }
        self.entries
            .retain(|entry| seen.insert(entry.identity.clone()));
        Ok(recorded)
    }

    pub(super) fn read(
        mut self,
        db: &Connection,
        repo: &Path,
        keep: bool,
    ) -> Result<Value, Box<dyn Error>> {
        if self
            .entries
            .iter()
            .any(|entry| entry.reason.trim().is_empty())
        {
            return Err("bulk refusal requires a reason".into());
        }
        let recorded = self.remove_recorded(db)?;
        let id = &self.id;
        let mut query = db.prepare(
            "SELECT kind,before,after,build_ticket,state FROM held_findings WHERE finding_id=?",
        )?;
        let mut renames = Vec::new();
        let mut owned = HashSet::new();
        for entry in &self.entries {
            let identity = &entry.identity;
            let mut rows = query.query([identity])?;
            let row = rows
                .next()?
                .ok_or_else(|| format!("unknown held finding {identity}"))?;
            if entry.disposition.is_none()
                && row.get::<_, String>(0)? == "rename"
                && matches!(
                    SingleNameChange::read(
                        &row.get::<_, String>(1)?,
                        &row.get::<_, String>(2)?,
                        NameChangePolicy::Refactor
                    ),
                    SingleNameChange::Changed { .. }
                )
            {
                renames.push(identity.clone());
            }
            if row.get::<_, String>(3)? == *id
                && matches!(row.get::<_, String>(4)?.as_str(), "filed" | "waived")
            {
                owned.insert(identity.as_str());
            }
        }
        let ticket = yield_path::ticket(db, id)?;
        if ticket.kind != "proposal"
            || !matches!(ticket.state.as_str(), "assigned" | "checkpointed")
        {
            return Err(format!(
                "{id}: refusal requires an assigned or checkpointed proposal ticket"
            )
            .into());
        }
        let members = ticket.ids.iter().collect::<HashSet<_>>();
        for entry in &self.entries {
            if !members.contains(&entry.identity) || !owned.contains(entry.identity.as_str()) {
                return Err(
                    format!("{}: finding does not belong to ticket {id}", entry.identity).into(),
                );
            }
        }
        let kept = ticket
            .ids
            .iter()
            .filter(|name| !owned.contains(name.as_str()))
            .collect::<Vec<_>>();
        let rules = if (keep || self.keep_decisions) && !self.entries.is_empty() {
            Some(decision_rules(db, id, &kept, &self.proposals)?)
        } else {
            None
        };
        if !renames.is_empty() {
            let proof = serde_json::to_value(FindingRequest::rename_proofs(
                &mut FindingSource::open(repo)?,
                db,
                renames,
                self.policy,
                Some("HEAD".into()),
            )?)?;
            if proof["observed"]["ledger_revision"] != json!({"revision":ticket.revision}) {
                return Err(LedgerChanged("bulk release").into());
            }
            let mut answers = proof["findings"]
                .as_array()
                .ok_or("missing rename proofs")?
                .iter()
                .peekable();
            for entry in &mut self.entries {
                if let Some(answer) = answers.next_if(|row| row["id"] == entry.identity) {
                    entry.disposition = disposition(&answer["rename_admission"])?;
                }
            }
            if answers.next().is_some() {
                return Err("unexpected rename proof order".into());
            }
        }
        Ok(
            json!({"status":if self.entries.is_empty(){"matching"}else{"ready"},"revision":ticket.revision,
            "recorded":recorded,"kept":kept,"edit":{"action":"refuse","entries":self.entries,"decision_rules":rules}}),
        )
    }
}

pub(super) fn disposition(admission: &Value) -> Result<Option<Disposition>, serde_json::Error> {
    match admission["status"].as_str() {
        Some(kind @ ("blocked" | "unproved")) => serde_json::from_value(
            json!({"kind":kind,"name":admission["name"].as_str().unwrap_or_default(),
            "reason":admission["reason"],"line":admission["line"],"text":admission["text"]}),
        )
        .map(Some),
        _ => Ok(None),
    }
}

fn decision_rules(
    db: &Connection,
    id: &str,
    kept: &[&String],
    proposals: &ProposalSource,
) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
    let mut statement=db.prepare("SELECT proposal,rule FROM held_findings WHERE state='filed' AND finding_id IN (SELECT value FROM json_each(?))")?;
    let mut remaining = HashSet::new();
    let mut rows = statement.query([serde_json::to_string(kept)?])?;
    while let Some(row) = rows.next()? {
        remaining.insert((
            row.get::<_, String>(0)?,
            rule_snapshot::base_rule(&row.get::<_, String>(1)?).to_owned(),
        ));
    }
    let mut statement=db.prepare("SELECT proposal FROM ticket_proposals WHERE ticket=?1 UNION ALL SELECT proposal FROM tickets WHERE id=?1 AND proposal!='' AND NOT EXISTS(SELECT 1 FROM ticket_proposals WHERE ticket=?1) ORDER BY proposal")?;
    let mut rules = BTreeMap::new();
    for issue in statement.query_map([id], |row| row.get::<_, String>(0))? {
        let issue = issue?;
        let rule = proposals
            .read(Path::new(&issue))?
            .header()
            .value("style_rule")
            .to_owned();
        if !remaining.contains(&(issue.clone(), rule.clone())) {
            return Err(format!(
                "{id}: refusal leaves issue {issue} without a finding of its rule {rule}"
            )
            .into());
        }
        let _ = rules.insert(issue, rule);
    }
    Ok(rules)
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use rusqlite::Connection;
    use serde_json::json;

    use super::decision_rules;
    use crate::queue::proposals::ProposalSource;

    #[test]
    fn a_decision_without_a_file_gives_its_rule() -> Result<(), Box<dyn Error>> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE held_findings(finding_id TEXT,proposal TEXT,rule TEXT,state TEXT);
            CREATE TABLE tickets(id TEXT,proposal TEXT);
            CREATE TABLE ticket_proposals(ticket TEXT,proposal TEXT);
            INSERT INTO held_findings VALUES
                ('a','/list/L1.md','names','filed'),('b','/list/L2.md','cases','filed');
            INSERT INTO ticket_proposals VALUES ('1','/list/L1.md'),('1','/list/L2.md');",
        )?;
        let decision = |rule: &str| json!({"fields": {"style_rule": [rule]}, "body": ""});
        let proposals = ProposalSource::Supplied(serde_json::from_value(json!({
            "/list/L1.md": decision("names"), "/list/L2.md": decision("cases"),
        }))?);
        let (first, second) = ("a".to_owned(), "b".to_owned());
        assert_eq!(
            serde_json::to_value(decision_rules(&db, "1", &[&first, &second], &proposals)?)?,
            json!({"/list/L1.md": "names", "/list/L2.md": "cases"})
        );
        let refusal = decision_rules(&db, "1", &[&first], &proposals)
            .err()
            .ok_or("the refusal left a decision without a finding")?;
        assert_eq!(
            refusal.to_string(),
            "1: refusal leaves issue /list/L2.md without a finding of its rule cases"
        );
        Ok(())
    }
}
