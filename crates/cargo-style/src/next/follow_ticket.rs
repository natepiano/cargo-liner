//! Read declarations and plan the ticket changes at the requested tip.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;
use std::path::PathBuf;

use rusqlite::Connection;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;

use super::follow::FollowReader;
use super::reply::FollowOutsideRefusal;
use super::reply::FollowResult;
use crate::declaration_reading::ApprovalSnapshot;
use crate::declaration_reading::DeclarationAnswer;
use crate::declaration_reading::DeclarationOutcome;
use crate::finding_anchor::FindingAnchor;
use crate::finding_source::FindingSource;
use crate::ledger_read;
use crate::ledger_read::FindingLookup;
use crate::ledger_read::HeldSite;
use crate::ledger_read::LedgerRevision;
use crate::ledger_read::LedgerSnapshot;
use crate::rule_snapshot::RuleSnapshot;
use crate::stage_times;
use crate::stage_times::Stage;

#[path = "follow_rows.rs"]
mod follow_rows;

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FollowSource {
    #[default]
    Ledger,
    Transaction(BTreeMap<String, Value>),
}

// The existing site reader uses SQL joins. Recreate only its input rows in memory.
// The caller supplies values. The reader owns all table and column names.
fn transaction_rows(rows: &BTreeMap<String, Value>) -> Result<Connection, Box<dyn Error>> {
    let db = Connection::open_in_memory()?;
    for &(table, columns) in follow_rows::TABLES {
        let Some(values) = rows.get(table) else {
            if table == "ledger_revision" {
                continue;
            }
            return Err(format!("missing follow input {table}").into());
        };
        let fields = columns.split_whitespace().enumerate().map(|(index, column)| {
            let field = format!("json_extract(value,'$[{index}]')");
            if table == "rule_texts" && column == "text" {
                format!("unhex({field}) AS text")
            } else {
                format!(r#"{field} AS "{column}""#)
            }
        }).collect::<Vec<_>>().join(",");
        db.execute(
            &format!("CREATE TABLE {table} AS SELECT {fields} FROM json_each(?1)"),
            [serde_json::to_string(values)?],
        )?;
    }
    db.execute_batch(
        "CREATE INDEX held_id ON held_findings(finding_id);
         CREATE INDEX ticket_id ON tickets(id);
         CREATE INDEX holder ON active_judgments(rule,ticket);
         CREATE INDEX cell ON active_judgments(rule,path);
         CREATE INDEX active_id ON active_judgments(id);
         CREATE INDEX history ON judgments(rule,ticket);"
    )?;
    Ok(db)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TicketFollow {
    tip:           String,
    ids:           Vec<String>,
    rules:         PathBuf,
    approvals:     Option<PathBuf>,
    #[serde(default)]
    outcomes_only: bool,
    #[serde(default)]
    revalidate:    bool,
    #[serde(default)]
    source:        FollowSource,
}

impl TicketFollow {
    pub(crate) fn read(&self, repo: &Path, ledger: &Path) -> Result<Value, Box<dyn Error>> {
        let mut source = FindingSource::open(repo)?;
        if let FollowSource::Transaction(rows) = &self.source {
            source.index_follow_tip(&self.tip);
            let db = transaction_rows(rows)?;
            return self.plan(&mut source, &db);
        }
        if self.revalidate {
            // The write changes the memo key. Read the proof without collecting derived writes.
            source.index_follow_tip(&self.tip);
            return LedgerSnapshot::read_projection(ledger, |db| self.plan(&mut source, db));
        }
        source.start_follow_memos("ticket-follow");
        source.read_ledger(ledger, |source, db| self.plan(source, db))
    }

    fn plan(
        &self,
        source: &mut FindingSource<'_>,
        db: &Connection,
    ) -> Result<Value, Box<dyn Error>> {
        let tip = ledger_read::read_synced_tip(db)?;
        if self.tip != tip {
            return Err(format!(
                "the synced tip moved from {} since the declarations were read; rerun",
                self.tip
            )
            .into());
        }
        let revision = LedgerRevision::read(db)?;
        let (sites, built) = LedgerSnapshot::read_sites_in(db, &tip, &self.ids)?;
        let pins = RuleSnapshot::read(&self.rules)?;
        let approvals = match &self.approvals {
            Some(path) => ApprovalSnapshot::read(path)?,
            None => ApprovalSnapshot::default(),
        };
        stage_times::during!(Stage::Selection, || {
            let mut reader = if self.revalidate {
                FollowReader::locked(pins, approvals, built)
            } else {
                FollowReader::new(&pins, approvals, built)
            };
            let mut grouped = Vec::with_capacity(sites.len());
            for (index, site) in sites.into_iter().enumerate() {
                let FindingLookup::Held(held) = site else {
                    return Err(format!("unknown held finding {}", self.ids[index]).into());
                };
                grouped.push((index, held));
            }
            grouped.sort_by(|(_, a), (_, b)| {
                a.finding
                    .history
                    .anchor_commit()
                    .cmp(b.finding.history.anchor_commit())
            });
            let mut rows = vec![Value::Null; self.ids.len()];
            let mut changes = Vec::new();
            for (index, held) in grouped {
                let id = &self.ids[index];
                let item = if self.revalidate {
                    reader.revalidate(source, &held, &tip)?
                } else {
                    reader.prove(source, id, &held, &tip, |_| Ok(()))?.0
                };
                let mut row = serde_json::to_value(Reading {
                    id,
                    anchor: &item.anchor,
                    answer: &item.answer,
                })?;
                if let FollowOutsideRefusal::Refused { proof } = &item.outside_refusal {
                    row["outside_rename"] = if self.outcomes_only {
                        serde_json::to_value(proof.evidence_line())?
                    } else {
                        serde_json::to_value(proof)?
                    };
                }
                rows[index] = row;
                if let Some(change) = change(id, &held, &item) {
                    // The change invalidates the site in the memo key.
                    source.discard_follow_memo(id);
                    changes.push((index, change));
                }
            }
            changes.sort_by_key(|(index, _)| *index);
            let mut moves = Vec::new();
            let mut follows = Vec::new();
            let mut renames = Vec::new();
            let mut removals = Vec::new();
            for (_, change) in changes {
                match change {
                    Change::Move(row) => moves.push(row),
                    Change::Follow(row) => follows.push(row),
                    Change::Rename(row) => renames.push(row),
                    Change::Remove(id) => removals.push(id),
                }
            }
            moves.extend(follows);
            let mut reservations = Vec::new();
            if !moves.is_empty() {
                let mut statement = db.prepare(
                    "SELECT DISTINCT h.build_ticket FROM json_each(?) m
                     JOIN held_findings h ON h.finding_id=json_extract(m.value,'$.identity')
                     LEFT JOIN tickets t ON t.id=h.build_ticket
                     WHERE h.build_ticket!='' AND (t.state IN ('assigned','checkpointed') OR t.id IS NULL)
                     ORDER BY h.build_ticket")?;
                let mut affected = statement.query([serde_json::to_string(&moves)?])?;
                while let Some(row) = affected.next()? {
                    reservations.push(row.get::<_, String>(0)?);
                }
            }
            stage_times::during!(Stage::Reply, || {
                Ok(
                    json!({"observed":{"synced_tip":tip,"ledger_revision":revision},"findings":rows,
                    "reservations":reservations,"moves":moves,"renames":renames,"removals":removals}),
                )
            })
        })
    }
}

#[derive(Serialize)]
struct Reading<'a> {
    id:     &'a str,
    #[serde(flatten)]
    anchor: &'a FindingAnchor,
    #[serde(flatten)]
    answer: &'a DeclarationAnswer,
}

enum Change {
    Move(Value),
    Follow(Value),
    Rename(Value),
    Remove(String),
}

fn change(id: &str, held: &HeldSite, item: &FollowResult) -> Option<Change> {
    let original = &held.finding.anchor;
    let commit = match &item.anchor {
        FindingAnchor::Anchored(anchor) => anchor.commit.as_str(),
        FindingAnchor::NeedsJudgment { .. } => "",
    };
    let relocation = |path: &str, line: usize| {
        json!({"identity":id,"path":path,"line":line,
        "from_path":original.path,"from_line":original.line,"from_commit":commit})
    };
    match &item.answer.declaration {
        DeclarationOutcome::Moved { path, line, .. } => Some(Change::Move(relocation(path, *line))),
        DeclarationOutcome::Renamed { path, line, .. } => {
            Some(Change::Rename(relocation(path, *line)))
        },
        DeclarationOutcome::Removed { .. } => Some(Change::Remove(id.to_owned())),
        _ => item
            .answer
            .unchanged_site()
            .map(|site| Change::Follow(relocation(site.path(), site.line()))),
    }
}
