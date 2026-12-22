//! Select the active peers on the caller connection.

use std::collections::BTreeMap;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde_json::Value;
use serde_json::json;

use super::peers;
use super::store::WriteError;
use super::store::WriteError::Refused;
use super::sync::git_read;

pub(super) fn read(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "decide-pipeline-merge-output" => merge_output(request),
        "decide-pipeline-cleanup" => {
            let (id, queued): (String, bool) = serde_json::from_str(request)?;
            Ok(json!(
                !queued
                    && db
                        .query_row("SELECT branch<>'' FROM tickets WHERE id=?", [id], |r| r
                            .get::<_, bool>(0))?
            ))
        },
        "decide-pipeline-release" => {
            let (id, held, error): (String, bool, Option<String>) = serde_json::from_str(request)?;
            Ok(match error {
                Some(error) => json!([
                    "merge",
                    format!("ticket {id}: holder releases stay pending: {error}")
                ]),
                None if held => json!(["defer", ""]),
                None => json!(["merge", ""]),
            })
        },
        "decide-pipeline-snapshots" => {
            let (repo, local, locations, branches): (
                String,
                String,
                BTreeMap<String, (String, String)>,
                Vec<(String, String)>,
            ) = serde_json::from_str(request)?;
            let mut heads = BTreeMap::new();
            let mut selected = Vec::new();
            for (unit, branch) in branches {
                let tree = locations
                    .get(&unit)
                    .filter(|(machine, _)| machine == &local)
                    .map_or(&repo, |(_, path)| path);
                if !std::path::Path::new(tree).is_dir() {
                    selected.push(Value::Null);
                    continue;
                }
                let head = heads.entry(tree).or_insert_with(|| {
                    git_read(tree, &["rev-parse", "--symbolic-full-name", "HEAD"])
                });
                match head {
                    Ok(current) if *current == branch => selected.push(json!(tree)),
                    Ok(_) => selected.push(Value::Null),
                    Err(error) => selected.push(json!({"repo":tree,"failure":error})),
                }
            }
            Ok(Value::Array(selected))
        },
        "decide-pipeline-merged" => {
            let [id]: [String; 1] = serde_json::from_str(request)?;
            let state: String =
                db.query_row("SELECT state FROM tickets WHERE id=?", [&id], |row| {
                    row.get(0)
                })?;
            match state.as_str() {
                "merged" => Ok(json!(true)),
                "checkpointed" => Ok(json!(false)),
                _ => Err(Refused(format!("{id}: cannot become merged from {state}"))),
            }
        },
        "decide-pipeline-base" => {
            let (id, locked, repo): (String, bool, String) = serde_json::from_str(request)?;
            let (base,state,pending):(String,String,bool)=db.query_row(
                "SELECT base,state,EXISTS(SELECT 1 FROM ticket_publications WHERE ticket=?1) FROM tickets WHERE id=?1",
                [&id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
            if base.is_empty() {
                if state != "assigned" {
                    return Err(Refused(format!(
                        "{id}: cannot record start commit in state {state}"
                    )));
                }
                if locked && pending {
                    return Err(Refused(format!("{id}: publication is pending")));
                }
            }
            if !locked && base.is_empty() {
                let branch: String =
                    db.query_row("SELECT branch FROM tickets WHERE id=?", [id], |row| {
                        row.get(0)
                    })?;
                return Ok(match resolve(&repo, &branch, &mut BTreeMap::new()) {
                    Ok(commit) => json!([false, commit]),
                    Err(error) => error,
                });
            }
            Ok(json!([true, base]))
        },
        "decide-pipeline-batch" => {
            let [id, expected]: [String; 2] = serde_json::from_str(request)?;
            let ticket=db.query_row("SELECT t.state,b.batch FROM tickets t LEFT JOIN ticket_batch_owners b ON b.ticket=t.id WHERE t.id=?",
                [&id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?))).optional()?;
            Ok(match ticket {
                Some((_, owner)) if owner.as_ref() != Some(&expected) => json!([owner]),
                Some((state, _)) => json!(state != "merged"),
                None => json!(false),
            })
        },
        "decide-pipeline-assign" => assignment(db, request),
        "decide-pipeline-drop" => drop_state(db, request),
        "decide-pipeline-pairs" => {
            let [repo, unit, resume]: [String; 3] = serde_json::from_str(request)?;
            pairs(db, &repo, unit, &resume)
        },
        "decide-pipeline-merge" => {
            let (unit, id, tip, showrunner): (String, String, String, bool) =
                serde_json::from_str(request)?;
            if tip.is_empty() || showrunner {
                return Ok(json!([]));
            }
            let mut query=db.prepare("SELECT id,checkpoint FROM tickets WHERE unit=?1 AND id<>?2 AND state='checkpointed'
                AND (checkpoint<>?3 OR id IN (SELECT predecessor FROM ticket_predecessors WHERE ticket=?2))
                ORDER BY length(id),id")?;
            let rows = query
                .query_map([&unit, &id, &tip], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, &tip))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json!(rows))
        },
        _ => Err(Refused("unknown pipeline decision".into())),
    }
}

fn merge_output(request: &str) -> Result<Value, WriteError> {
    type Release = (String, bool, bool);
    let (blocked, pending, releases, waiters): (Option<String>, String, Vec<Release>, usize) =
        serde_json::from_str(request)?;
    if let Some(line) = blocked {
        return Ok(json!([false, [], format!("{line}; rerun ticket merge")]));
    }
    let mut lines = Vec::new();
    let mut errors = Vec::new();
    if !pending.is_empty() && releases.iter().all(|(line, ..)| *line != pending) {
        lines.push(("stderr", format!("style_ledger: {pending}")));
    }
    for (line, held, holder) in releases {
        if !held {
            lines.push(("stdout", line));
        } else if holder {
            lines.push(("stderr", format!("style_ledger: {line}")));
        } else {
            errors.push(format!("{line}; rerun ticket merge"));
        }
    }
    Ok(json!([waiters > 0, lines, errors.join("\n")]))
}

fn pairs(db: &Connection, repo: &str, mut unit: String, resume: &str) -> Result<Value, WriteError> {
    if !resume.is_empty() {
        let (owner, state): (String, String) = db
            .query_row("SELECT unit,state FROM tickets WHERE id=?", [resume], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?
            .ok_or_else(|| Refused(format!("unknown ticket {resume}")))?;
        if matches!(state.as_str(), "merged" | "dropped") {
            return Err(Refused(format!(
                "{resume}: cannot resume or gate from {state}"
            )));
        }
        if state != "queued" {
            let _ = super::reservation::saved(db, resume)?;
        }
        unit = owner;
    }
    let mut query = db.prepare(
        "SELECT p.predecessor,p.ticket FROM ticket_predecessors p
        JOIN tickets t ON t.id=p.ticket JOIN tickets peer ON peer.id=p.predecessor
        WHERE t.state<>'dropped' AND peer.state<>'dropped'
        AND (t.state IN ('assigned','checkpointed') OR peer.state IN ('assigned','checkpointed'))
        AND (?1='' OR t.unit=?1)",
    )?;
    let mut rows = query.query([unit])?;
    let mut pairs = Vec::new();
    let mut refs = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let left: String = row.get(0)?;
        let right: String = row.get(1)?;
        match pair(db, repo, &left, &right, &mut refs) {
            Ok(value) => {
                let failed = value.get("git").is_some();
                pairs.push(value);
                if failed {
                    break;
                }
            },
            Err(Refused(reason)) => {
                pairs.push(json!({"failure":reason,"left":left,"right":right}));
                break;
            },
            Err(error) => return Err(error),
        }
    }
    Ok(Value::Array(pairs))
}

fn pair(
    db: &Connection,
    repo: &str,
    left: &str,
    right: &str,
    refs: &mut BTreeMap<String, String>,
) -> Result<Value, WriteError> {
    let (synced, branch): (String, String) = db
        .query_row("SELECT tip,style_branch FROM sync WHERE id=1", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?
        .ok_or_else(|| Refused("no synced tip; run set-tip first".into()))?;
    let mut live = BTreeMap::new();
    let mut commits = vec![synced];
    let mut style = String::new();
    if !branch.is_empty() {
        style = match resolve(repo, &branch, refs) {
            Ok(commit) => commit,
            Err(failure) => return Ok(failure),
        };
        live.insert(branch, style.clone());
        commits.push(style.clone());
    }
    let mut tickets = Vec::new();
    let mut checkpoints = db.prepare(peers::CHECKPOINTS)?;
    for id in [left, right] {
        let (unit, state, branch, base, checkpoint): (String, String, String, String, String) = db
            .query_row(
                "SELECT unit,state,branch,base,checkpoint FROM tickets WHERE id=?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?;
        if base.is_empty() || (state != "assigned" && checkpoint.is_empty()) {
            return Err(Refused(format!(
                "{id}: footprint has no base or checkpoint"
            )));
        }
        let mut end = checkpoint;
        if state == "assigned" {
            let tip = match resolve(repo, &branch, refs) {
                Ok(commit) => commit,
                Err(failure) => return Ok(failure),
            };
            live.insert(branch.clone(), tip.clone());
            commits.push(tip.clone());
            if end.is_empty() {
                end = tip;
            }
        }
        commits.extend([base.clone(), end.clone()]);
        let plan: Value = serde_json::from_str(&super::reservation::saved(db, id)?)?;
        let peers = peers::checkpoints(&mut checkpoints, id)?;
        tickets.push(json!({"unit":unit,"branch":branch,"snapshot":(state=="assigned").then_some((&unit,&branch)),"plan":plan,"base":base,"end":end,"peers":peers}));
    }
    commits.sort_unstable();
    commits.dedup();
    Ok(
        json!({"left":left,"right":right,"style":style,"tickets":tickets,"commits":commits,"refs":live}),
    )
}

fn resolve(repo: &str, branch: &str, refs: &mut BTreeMap<String, String>) -> Result<String, Value> {
    if let Some(tip) = refs.get(branch) {
        return Ok(tip.clone());
    }
    let peel = format!("{branch}^{{commit}}");
    let args = ["rev-parse", "--verify", &peel];
    let tip = git_read(repo, &args)?;
    let _ = refs.insert(branch.to_owned(), tip.clone());
    Ok(tip)
}

fn drop_state(db: &Connection, request: &str) -> Result<Value, WriteError> {
    let (id, required, batch): (String, Option<String>, Option<String>) =
        serde_json::from_str(request)?;
    let (state, owner, pending): (String, Option<String>, bool) = db.query_row(
        "SELECT state,(SELECT batch FROM ticket_batch_owners WHERE ticket=?1),
         EXISTS(SELECT 1 FROM ticket_publications WHERE ticket=?1) FROM tickets WHERE id=?1",
        [&id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if let Some(expected) = required
        && state != expected
    {
        return Err(Refused(format!(
            "{id}: expected a {expected} ticket, found {state}"
        )));
    }
    if pending {
        return Err(Refused(format!("{id}: publication is pending")));
    }
    if batch.is_some() && batch != owner {
        return Ok(json!([owner]));
    }
    if state == "merged" {
        return Err(Refused(format!("{id}: cannot become dropped from merged")));
    }
    Ok(json!(state == "dropped"))
}

fn assignment(db: &Connection, request: &str) -> Result<Value, WriteError> {
    let (repo, id, branch, bulk, limit, locked): (
        String,
        String,
        String,
        bool,
        Option<usize>,
        bool,
    ) = serde_json::from_str(request)?;
    let (unit, state, current): (String, String, String) = db.query_row(
        "SELECT unit,state,branch FROM tickets WHERE id=?",
        [&id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if state == "assigned" {
        if current != branch {
            return Err(Refused(format!("{id}: assigned to branch {current}")));
        }
        if let Err(error) = git_read(&repo, &["check-ref-format", &branch]) {
            return Ok(error);
        }
        return Ok(json!(true));
    }
    if state != "queued" {
        return Err(Refused(format!(
            "{id}: cannot become assigned from {state}"
        )));
    }
    let mut query=db.prepare("SELECT id,state,branch,base,checkpoint FROM tickets WHERE unit=?1 AND state IN ('assigned','checkpointed')
             AND NOT (?2 AND EXISTS(SELECT 1 FROM ticket_batch_owners WHERE ticket=?3)) ORDER BY created_at,id")?;
    let rows = query
        .query_map(rusqlite::params![unit, bulk, id], |row| {
            Ok([
                row.get::<_, String>(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ])
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let assigned = rows
        .iter()
        .filter(|peer| peer[1] == "assigned")
        .collect::<Vec<_>>();
    let waiting = rows.len() - assigned.len();
    if waiting < 2 && !assigned.is_empty() && limit.is_none() {
        return Ok(Value::Null);
    }
    if waiting >= 2 || (!assigned.is_empty() && assigned.len() >= limit.unwrap_or(1)) {
        let [peer, status, ..] = assigned.first().copied().unwrap_or(&rows[0]);
        return Err(Refused(format!(
            "{id}: unit {unit} already has {peer} in state {status}"
        )));
    }
    if let Err(error) = git_read(&repo, &["check-ref-format", &branch]) {
        return Ok(error);
    }
    let mut refs = BTreeMap::new();
    let mut tip = String::new();
    if !rows.is_empty() {
        tip = match resolve(&repo, &branch, &mut refs) {
            Ok(value) => value,
            Err(error) => return Ok(error),
        };
        if rows.len() == 1 && rows[0][1] == "checkpointed" && tip != rows[0][4] {
            return Err(Refused(format!(
                "{id}: branch must start at waiting checkpoint {}",
                rows[0][4]
            )));
        }
    }
    let mut predecessors = BTreeMap::new();
    if locked {
        for [peer, status, name, base, _] in rows {
            let commit = if status == "assigned" && base.is_empty() {
                match resolve(&repo, &name, &mut refs) {
                    Ok(value) => Some(value),
                    Err(error) => return Ok(error),
                }
            } else {
                None
            };
            let _ = predecessors.insert(peer, commit);
        }
    }
    Ok(json!([tip, predecessors]))
}
