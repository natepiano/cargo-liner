//! Select obsolete findings and tickets in the caller's ledger snapshot.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use rusqlite::Connection;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::write_error::WriteError;

#[derive(Deserialize)]
struct Rule {
    blob:        String,
    tier:        String,
    input_scope: String,
    identities:  BTreeMap<String, String>,
}

impl Rule {
    fn matches(&self, pin: &str) -> bool {
        self.identities
            .get(pin)
            .is_some_and(|old| !old.is_empty() && Some(old) == self.identities.get(&self.blob))
    }
}

fn base(rule: &str) -> &str { rule.strip_suffix("#uncovered").unwrap_or(rule) }

pub(super) fn pins(db: &Connection) -> Result<Value, WriteError> {
    let mut query = db.prepare("SELECT rule,rule_blob FROM held_findings WHERE state IN ('filed','unfiled')
        UNION SELECT p.key,p.value FROM tickets t,json_each(t.rule_blobs) p WHERE t.state IN ('queued','assigned')
        UNION SELECT rule,rule_blob FROM rule_generations WHERE rule_blob!=''
        UNION SELECT j.rule,j.rule_blob FROM active_judgments j")?;
    let mut pins = BTreeMap::<String, BTreeSet<String>>::new();
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let rule: String = row.get(0)?;
        pins.entry(base(&rule).to_owned())
            .or_default()
            .insert(row.get(1)?);
    }
    Ok(json!(pins))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum SourceProof {
    Select,
    Checked(BTreeMap<String, Value>),
}

pub(super) fn plan(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let (rules, proof): (BTreeMap<String, Rule>, SourceProof) = serde_json::from_str(input)?;
    let mut candidates = BTreeSet::new();
    let revision: i64 = db.query_row(
        "SELECT revision FROM ledger_revision WHERE id=1",
        [],
        |row| row.get(0),
    )?;
    let mut withdrawn = Vec::new();
    let mut kept = Vec::new();
    let mut obsolete = BTreeSet::new();
    let mut query=db.prepare("SELECT h.finding_id,h.rule,h.rule_blob,h.build_ticket,t.state,
        h.state='unfiled' AND EXISTS(SELECT 1 FROM sync WHERE id=1)
        AND NOT EXISTS(SELECT 1 FROM tickets WHERE id=h.ticket AND state IN ('assigned','checkpointed'))
        AND EXISTS(SELECT 1 FROM active_judgments j WHERE j.rule=h.rule AND j.ticket!=h.ticket
          AND j.verdict!='removed' AND j.recorded_at>CASE WHEN h.followed_at!='' THEN h.updated_at ELSE h.created_at END)
        FROM held_findings h LEFT JOIN tickets t ON t.id=h.build_ticket
        WHERE h.state IN ('filed','unfiled') ORDER BY h.rule,h.rule_blob,h.created_at,h.finding_id")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        let Some(rule) = rules.get(base(&name)) else {
            continue;
        };
        let pin: String = row.get(2)?;
        let id: String = row.get(0)?;
        let changed = !rule.matches(&pin);
        let reason = if changed {
            json!({"kind":"rule_body_changed","rule_blob":rule.blob})
        } else if row.get::<_, bool>(5)? {
            match &proof {
                SourceProof::Select => {
                    let scope = if rule.tier == "D" && rule.input_scope == "manifest" {
                        "manifest"
                    } else {
                        "file"
                    };
                    candidates.insert((name, pin, scope));
                    continue;
                },
                SourceProof::Checked(judgments) => {
                    let Some(judgment) = judgments.get(&id) else {
                        continue;
                    };
                    judgment.clone()
                },
            }
        } else {
            continue;
        };
        let ticket: String = row.get(3)?;
        let mut item = json!({"finding_id":id,"reason":reason});
        let state: Option<String> = row.get(4)?;
        if !ticket.is_empty() && state.is_none() {
            return Err(WriteError::Refused(format!("unknown ticket {ticket}")));
        }
        let protected = if changed {
            matches!(state.as_deref(), Some("checkpointed" | "merged"))
        } else {
            !ticket.is_empty() && state.as_deref() != Some("dropped")
        };
        if protected {
            item["ticket"] = json!(ticket);
            kept.push(item);
        } else {
            if changed {
                obsolete.insert(ticket);
            }
            withdrawn.push(item);
        }
    }
    if !candidates.is_empty() {
        return Ok(json!({"status":"source_proof","candidates":candidates,"revision":revision}));
    }
    let (cancelled, owners) = cancelled_tickets(db, &rules, &obsolete)?;
    let (generations, previous) = changed_generations(db, &rules)?;
    let pins = rules
        .iter()
        .map(|(name, rule)| (name, &rule.blob))
        .collect::<BTreeMap<_, _>>();
    Ok(
        json!({"observed":{"ledger_revision":{"revision":revision}},"rule_pins":pins,"withdrawn":withdrawn,"kept":kept,
        "cancelled":cancelled,"drop_owners":owners,"previous_blobs":previous,"generations":generations}),
    )
}

type Generations = (Vec<Value>, BTreeMap<String, String>);
fn changed_generations(
    db: &Connection,
    rules: &BTreeMap<String, Rule>,
) -> Result<Generations, WriteError> {
    let mut generations = Vec::new();
    let mut previous = BTreeMap::new();
    let mut query =
        db.prepare("SELECT rule,rule_blob,generation FROM rule_generations ORDER BY rule")?;
    let mut judgments=db.prepare("SELECT id,rule_blob FROM active_judgments WHERE rule IN (?,?) AND verdict!='removed' ORDER BY id")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        let blob: String = row.get(1)?;
        let rule = rules.get(&name);
        if rule.map_or(blob.is_empty(), |r| !blob.is_empty() && r.matches(&blob)) {
            continue;
        }
        let mut fresh = Vec::new();
        if let Some(rule) = rule {
            let mut candidates = judgments.query(params![name, format!("{name}#uncovered")])?;
            while let Some(candidate) = candidates.next()? {
                if rule.matches(&candidate.get::<_, String>(1)?) {
                    fresh.push(candidate.get::<_, i64>(0)?);
                }
            }
        }
        let generation: i64 = row.get(2)?;
        generations.push(json!({"rule":name,"generation":generation,"current_blob":rule.map_or("",|r|r.blob.as_str()),"fresh_judgments":fresh}));
        previous.insert(name, blob);
    }
    Ok((generations, previous))
}

type Cancellations = (Vec<String>, BTreeMap<String, String>);
fn cancelled_tickets(
    db: &Connection,
    rules: &BTreeMap<String, Rule>,
    obsolete: &BTreeSet<String>,
) -> Result<Cancellations, WriteError> {
    let mut cancelled = Vec::new();
    let mut owners = BTreeMap::new();
    let mut tickets=db.prepare("SELECT id,rule_blobs,unit,branch FROM tickets WHERE state IN ('queued','assigned') ORDER BY id")?;
    let mut rows = tickets.query([])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let pins: BTreeMap<String, String> = serde_json::from_str(&row.get::<_, String>(1)?)?;
        if obsolete.contains(&id)
            || pins
                .iter()
                .any(|(name, pin)| rules.get(base(name)).is_some_and(|rule| !rule.matches(pin)))
        {
            if !row.get::<_, String>(3)?.is_empty() {
                owners.insert(id.clone(), row.get::<_, String>(2)?);
            }
            cancelled.push(id);
        }
    }
    Ok((cancelled, owners))
}
