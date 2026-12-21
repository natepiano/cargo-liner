//! Decide ledger operations on the connection that owns the transaction.

use std::collections::BTreeMap;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde_json::Value;
use serde_json::json;

use super::berth;
use super::create::TicketDraft;
use super::fold;
use super::pins;
use super::pipeline;
use super::publication;
use super::reservation;
use super::staff;
use super::store::WriteError;

pub(super) fn decide(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "decide-build-inputs" => super::build_inputs::read(db, request),
        "decide-withdrawal-pins" => super::withdrawal::pins(db),
        "decide-withdrawal" => super::withdrawal::plan(db, request),
        "decide-candidate-owner" | "decide-listing" | "decide-listed-sites" => {
            super::candidates::read(db, action, request)
        },
        "decide-checkpoint" => {
            let [request]: [super::checkpoint::Request; 1] = serde_json::from_str(request)?;
            request.read(db)
        },
        name if name.starts_with("decide-finding-") => super::findings::decide(db, name, request),
        name if name.starts_with("decide-record-") => super::record::decide(db, name, request),
        "decide-handoff" => {
            let [request]: [super::handoff::Request; 1] = serde_json::from_str(request)?;
            request.read(db)
        },
        "decide-coverage" => {
            let [request]: [super::coverage::Request; 1] = serde_json::from_str(request)?;
            request.read(db)
        },
        name if name.starts_with("decide-claim-") => berth::decide(db, name, request),
        name if name.starts_with("decide-pipeline-") => pipeline::read(db, name, request),
        name if name.starts_with("decide-reservation-") => reservation::read(db, name, request),
        "decide-restore" => {
            let [id]: [String; 1] = serde_json::from_str(request)?;
            publication::restorable(db, &id)?;
            Ok(Value::Null)
        },
        "decide-style-branch" => {
            let branch: Option<String> = db
                .query_row("SELECT style_branch FROM main.sync WHERE id=1", [], |row| {
                    row.get(0)
                })
                .optional()?;
            Ok(json!(branch.unwrap_or_default()))
        },
        "decide-merge-pending" => {
            let [id]: [String; 1] = serde_json::from_str(request)?;
            let merged: bool = db
                .query_row(
                    "SELECT state='merged' FROM main.tickets WHERE id=?",
                    [&id],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| WriteError::Refused(format!("unknown ticket {id}")))?;
            if !merged {
                return Ok(Value::Null);
            }
            let mut query = db.prepare("SELECT finding_id,kind FROM main.held_findings WHERE build_ticket=? AND state='filed' ORDER BY finding_id")?;
            let pending = query
                .query_map([id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(json!(pending))
        },
        "decide-summary" => {
            let summary: (i64, i64, Option<String>, String, String) = db.query_row(
                "SELECT (SELECT COUNT(DISTINCT proposal) FROM main.held_findings WHERE state='filed'),
                 pending.total, pending.oldest, sync.synced_at, sync.tip
                 FROM main.sync CROSS JOIN (SELECT COUNT(*) AS total, MIN(created_at) AS oldest
                     FROM main.handoffs WHERE state!='merged') AS pending WHERE sync.id=1", [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)))
                .optional()?.ok_or_else(|| WriteError::Refused("no synced tip; run set-tip first".to_owned()))?;
            type Counts = (String, i64, i64, i64, i64);
            let (rules, tiers): (Vec<Counts>, Vec<String>) = serde_json::from_str(request)?;
            let (mut done, mut progress, mut current, mut total, mut stale) = (0, 0, 0, 0, 0);
            for (tier, fresh, old, open, awaiting) in rules {
                let cells = fresh + old + open + awaiting;
                if matches!(tier.as_str(), "A" | "B" | "C" | "D") {
                    progress += 1;
                    done += i64::from(cells == fresh);
                }
                current += fresh;
                total += cells;
                stale += old;
            }
            let unknown = tiers.iter().filter(|tier| *tier == "unclassified").count();
            let percent = if total == 0 {
                0.0
            } else {
                100.0 * current as f64 / total as f64
            };
            Ok(json!([summary, done, progress, unknown, percent, stale]))
        },
        "decide-fold-members" => {
            let [id]: [String; 1] = serde_json::from_str(request)?;
            Ok(json!(fold::members(db, Some(&id))?))
        },
        "decide-fold-available" => {
            let [id]: [String; 1] = serde_json::from_str(request)?;
            Ok(json!(fold::available(db, &id)?))
        },
        "decide-add-scope" => check_scope(db, request),
        "decide-add" => {
            let (draft, extra): (TicketDraft, bool) = serde_json::from_str(request)?;
            Ok(json!(draft.admit(
                db,
                &serde_json::from_str::<Vec<String>>(&draft.rules)?,
                &serde_json::from_str::<Vec<String>>(&draft.finding_ids)?,
                extra
            )?))
        },
        name if name.starts_with("decide-staff-") => staff::decide(db, name, request),
        "decide-texts" | "decide-pin" => pins::read(db, action, request),
        "decide-revision" => {
            let [selection]: [bool; 1] = serde_json::from_str(request)?;
            if selection && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='ledger_revision')",
                [], |row| row.get::<_, bool>(0))? {
                return Ok(Value::Null);
            }
            let revision = db
                .query_row(
                    "SELECT revision FROM ledger_revision WHERE id=1",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?;
            let missing = if selection {
                "ledger_revision: missing row 1"
            } else {
                "the ledger has no revision"
            };
            revision
                .map(Value::from)
                .ok_or_else(|| WriteError::Refused(missing.into()))
        },

        "decide-sync" => {
            let (tip, branch, ensure): (String, Option<String>, bool) =
                serde_json::from_str(request)?;
            let Some(name) = branch else {
                return Ok(Value::Null);
            };
            let normalized = format!(
                "refs/heads/{}",
                name.strip_prefix("refs/heads/").unwrap_or(&name)
            );
            if ensure
                && db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sync WHERE id=1 AND tip=? AND style_branch=?)",
                    [&tip, &normalized],
                    |row| row.get::<_, bool>(0),
                )?
            {
                return Ok(Value::Null);
            }
            Ok(json!(normalized))
        },

        _ => Err(WriteError::Refused("unknown ledger decision".into())),
    }
}

fn check_scope(db: &Connection, request: &str) -> Result<Value, WriteError> {
    let (ticket, ids, directories, families, member, family): (
        String,
        Vec<String>,
        Vec<String>,
        BTreeMap<String, String>,
        String,
        String,
    ) = serde_json::from_str(request)?;
    let mut query = db.prepare("SELECT path,rule FROM main.held_findings WHERE finding_id=?")?;
    for id in ids {
        let (path, rule): (String, String) = query
            .query_row([&id], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?
            .ok_or_else(|| WriteError::Refused(format!("unknown held finding {id}")))?;
        // The tip lists the innermost crate first.
        let owner = directories
            .iter()
            .map(String::as_str)
            .find(|&dir| {
                dir == "."
                    || dir == path
                    || path
                        .strip_prefix(dir.trim_end_matches('/'))
                        .is_some_and(|suffix| suffix.starts_with('/'))
            })
            .unwrap_or(".");
        if owner != member || families.get(&rule) != Some(&family) {
            return Err(WriteError::Refused(format!(
                "{ticket}: combined decisions must share one family and crate"
            )));
        }
    }
    Ok(Value::Null)
}
