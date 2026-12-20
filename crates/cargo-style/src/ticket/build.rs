//! Choose build effects from one ledger snapshot.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::error::Error;
use std::path::Path;
use std::path::PathBuf;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::bulk;
use super::recheck;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::ledger_read::LedgerRevision;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Decision {
    MarkBuilt {
        id:     String,
        policy: Option<PathBuf>,
    },
    MarkUnbuilt {
        names: Vec<String>,
        by:    String,
    },
    MarkBuiltAtMerge {
        names:  Vec<String>,
        merge:  String,
        by:     Option<String>,
        policy: Option<PathBuf>,
    },
    ReturnToFiled(BTreeMap<String, Option<String>>),
    RecordPersonApplied(BTreeMap<String, String>),
}

pub(super) fn read(
    db: &Connection,
    repo: &Path,
    decision: Decision,
) -> Result<Value, Box<dyn Error>> {
    let revision = json!(LedgerRevision::read(db)?);
    let mut effects = Vec::new();
    match decision {
        Decision::MarkBuilt { id, policy } => {
            if state(db, &id)? != "built" {
                let (ticket, checkpoint) = merged(db, &id, false)?;
                let rows = recheck::proofs(
                    &mut FindingSource::open(repo)?,
                    db,
                    policy.as_deref(),
                    &revision,
                    checkpoint,
                    vec![id],
                )?;
                return results(&revision, &rows, &format!("{ticket} checkpoint"), Some(""));
            }
        },
        Decision::MarkUnbuilt { names, by } => {
            let ids = named(db, &names)?;
            for id in &ids {
                merged(db, id, true)?;
            }
            effects.push(json!({"unbuilt":{"identities":ids,"person":by}}));
        },
        Decision::MarkBuiltAtMerge {
            names,
            merge,
            by,
            policy,
        } => {
            let mut source = FindingSource::open(repo)?;
            let MergePlan {
                commit,
                ids,
                refusal,
            } = at_merge(db, &mut source, &merge, &names)?;
            let rows = if ids.is_empty() {
                Vec::new()
            } else {
                recheck::proofs(
                    &mut source,
                    db,
                    policy.as_deref(),
                    &revision,
                    commit.clone(),
                    ids,
                )?
            };
            let mut reply = results(&revision, &rows, &merge, by.as_deref())?;
            if let Some(reason) = refusal
                && reply.get("refusal").is_none()
            {
                return Err(reason.into());
            }
            reply["commit"] = json!(commit);
            return Ok(reply);
        },
        Decision::ReturnToFiled(readings) => {
            for (id, by) in readings {
                require_built(db, &id)?;
                let person = by.map_or_else(|| json!("preserve"), |name| json!({"by":name}));
                effects.push(json!({"refile":{"identity":id,"person":person}}));
            }
        },
        Decision::RecordPersonApplied(readings) => {
            for (id, by) in readings {
                require_built(db, &id)?;
                effects.push(json!({"confirm":{"identity":id,"person":by}}));
            }
        },
    }
    Ok(json!({"revision":revision,"effects":effects}))
}

fn results(
    revision: &Value,
    rows: &[Value],
    target: &str,
    by: Option<&str>,
) -> Result<Value, Box<dyn Error>> {
    let mut effects = Vec::new();
    for row in rows {
        let id = row["id"].as_str().ok_or("missing finding identity")?;
        let check = recheck::outcome(row)?;
        let person = match check["status"].as_str() {
            Some("applied_in_code") => "",
            Some("blocked" | "unproved") => {
                let reason = check["reason"].as_str().ok_or("missing refusal reason")?;
                return Ok(
                    json!({"revision":revision,"refusal":format!("{id}: {reason}"),
                    "effects":[{"block":{"identity":id,"disposition":bulk::disposition(check)?}}]}),
                );
            },
            Some("not_applied") => {
                let path = check["path"].as_str().ok_or("missing rename path")?;
                return Err(format!("{id}: rename not applied in {path} at {target}").into());
            },
            Some("no_applied_check") => {
                let kind = check["kind"].as_str().ok_or("missing finding kind")?;
                by.ok_or_else(||format!("{id}: {kind} has no applied check at {target}; pass --by after reading the code"))?
            },
            _ => return Err("unknown applied evidence".into()),
        };
        effects.push(json!({"built":{"identity":id,"person":person}}));
    }
    Ok(json!({"revision":revision,"effects":effects}))
}

fn named(db: &Connection, names: &[String]) -> Result<Vec<String>, Box<dyn Error>> {
    let mut query = db.prepare("SELECT finding_id FROM held_findings ORDER BY finding_id")?;
    let ids = query
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut found = BTreeSet::new();
    for name in names {
        let start = ids.partition_point(|id| id < name);
        let count = ids[start..].partition_point(|id| id.starts_with(name));
        match count {
            0 => return Err(format!("no finding {name}").into()),
            1 => {
                found.insert(ids[start].clone());
            },
            _ => return Err(format!("{name} matches {count} findings").into()),
        }
    }
    Ok(found.into_iter().collect())
}

fn state(db: &Connection, id: &str) -> Result<String, Box<dyn Error>> {
    db.query_row(
        "SELECT state FROM held_findings WHERE finding_id=?",
        [id],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| format!("unknown held finding {id}").into())
}

fn require_built(db: &Connection, id: &str) -> Result<(), Box<dyn Error>> {
    if state(db, id)? != "built" {
        return Err(format!("{id}: finding is not built").into());
    }
    Ok(())
}

fn filed(db: &Connection, id: &str, unbuilt: bool) -> Result<String, Box<dyn Error>> {
    let current = state(db, id)?;
    if current != "filed" {
        let target = if unbuilt { "unbuilt" } else { "built" };
        return Err(format!("{id}: cannot mark a {current} finding {target}").into());
    }
    let ticket: String = db.query_row(
        "SELECT build_ticket FROM held_findings WHERE finding_id=?",
        [id],
        |row| row.get(0),
    )?;
    if !ticket.is_empty() {
        let status: String = db
            .query_row("SELECT state FROM tickets WHERE id=?", [&ticket], |row| {
                row.get(0)
            })
            .optional()?
            .ok_or_else(|| format!("unknown ticket {ticket}"))?;
        if !matches!(status.as_str(), "merged" | "dropped") {
            return Err(format!("{id}: build ticket {ticket} still holds the finding").into());
        }
    }
    Ok(ticket)
}

fn merged(db: &Connection, id: &str, unbuilt: bool) -> Result<(String, String), Box<dyn Error>> {
    let ticket = filed(db, id, unbuilt)?;
    let checkpoint = db
        .query_row(
            "SELECT checkpoint FROM tickets WHERE id=? AND state='merged'
        AND (NOT ? OR kind='proposal')",
            params![ticket, unbuilt],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| format!("{id}: no merged build ticket"))?;
    Ok((ticket, checkpoint))
}

// Check earlier findings before reporting a later history refusal.
struct MergePlan {
    commit:  String,
    ids:     Vec<String>,
    refusal: Option<String>,
}

fn at_merge(
    db: &Connection,
    source: &mut FindingSource<'_>,
    merge: &str,
    names: &[String],
) -> Result<MergePlan, Box<dyn Error>> {
    let CommitResolution::Resolved(commit) = source.resolve_commit(merge)? else {
        return Err(format!("{merge}: no such commit").into());
    };
    let commit = commit.clone();
    let tip: String = db
        .query_row("SELECT tip FROM sync WHERE id=1", [], |row| row.get(0))
        .optional()?
        .ok_or("no synced tip; run set-tip first")?;
    if !source.is_ancestor(&commit, &tip)? {
        return Err(format!("{merge} is not on the synced branch at {tip:.7}").into());
    }
    let ids = named(db, names)?;
    let mut links = BTreeMap::<String, BTreeMap<String, String>>::new();
    let mut judging = BTreeMap::new();
    let mut revisions = BTreeMap::new();
    let mut query = db.prepare(
        "SELECT j.checkpoint,j.base FROM held_findings h
        JOIN tickets j ON j.id=h.ticket WHERE h.finding_id=?",
    )?;
    for id in &ids {
        let build = filed(db, id, false)?;
        if !build.is_empty()
            && let Some(checkpoint) = db
                .query_row(
                    "SELECT checkpoint FROM tickets WHERE id=? AND state!='dropped'",
                    [&build],
                    |row| row.get(0),
                )
                .optional()?
        {
            links
                .entry(id.clone())
                .or_default()
                .insert(build, checkpoint);
        }
        if let Some(pair) = query
            .query_row([id], |row| Ok([row.get::<_, String>(0)?, row.get(1)?]))
            .optional()?
        {
            for revision in &pair {
                if !revision.is_empty() {
                    revisions.insert(
                        revision.clone(),
                        CommitResolution::Resolved(revision.clone()),
                    );
                }
            }
            judging.insert(id.clone(), pair);
        }
    }
    let _ = source.confirm_follow_commits(revisions);
    listing_tickets(db, &ids, &mut links)?;
    let mut checked = Vec::new();
    for id in ids {
        if let Some(pair) = judging.get(&id) {
            for revision in pair {
                if !revision.is_empty()
                    && let CommitResolution::Resolved(judged) = source.resolve_commit(revision)?
                {
                    let judged = judged.clone();
                    if judged != commit && source.is_ancestor(&commit, &judged)? {
                        return Ok(MergePlan {
                            commit,
                            ids: checked,
                            refusal: Some(format!(
                                "{id}: {merge} is older than {judged:.7}, where the finding was judged"
                            )),
                        });
                    }
                    break;
                }
            }
        }
        if let Some(linked) = links.get(&id) {
            for (ticket, checkpoint) in linked {
                if !checkpoint.is_empty() && !source.is_ancestor(checkpoint, &commit)? {
                    return Ok(MergePlan {
                        commit,
                        ids: checked,
                        refusal: Some(format!(
                            "{id}: {merge} does not contain {ticket}'s checkpoint {checkpoint:.7}"
                        )),
                    });
                }
            }
        }
        checked.push(id);
    }
    Ok(MergePlan {
        commit,
        ids: checked,
        refusal: None,
    })
}

fn listing_tickets(
    db: &Connection,
    ids: &[String],
    links: &mut BTreeMap<String, BTreeMap<String, String>>,
) -> Result<(), Box<dyn Error>> {
    let mut tickets = db.prepare(
        "SELECT id,checkpoint,finding_ids FROM tickets WHERE state!='dropped' AND checkpoint!=''",
    )?;
    let mut rows = tickets.query([])?;
    while let Some(row) = rows.next()? {
        let ticket: String = row.get(0)?;
        let checkpoint: String = row.get(1)?;
        for id in serde_json::from_str::<Vec<String>>(row.get_ref(2)?.as_str()?)? {
            if ids.binary_search(&id).is_ok() {
                links
                    .entry(id)
                    .or_default()
                    .insert(ticket.clone(), checkpoint.clone());
            }
        }
    }
    Ok(())
}
