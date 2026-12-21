//! Select the active peers on the caller connection.

use std::collections::BTreeMap;
use std::process::Command;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde_json::Value;
use serde_json::json;

use super::checkpoint::Request;
use super::peers;
use super::store::WriteError;
use super::store::WriteError::Refused;

pub(super) fn read(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "decide-pipeline-state" => {
            let (id, target, commit, branch, (run, phase)): (
                String,
                String,
                String,
                String,
                (String, String),
            ) = serde_json::from_str(request)?;
            if target == "checkpointed" {
                return Request::Arrived(id, commit, [run, phase]).read(db);
            }
            let (state, assigned): (String, String) = db.query_row(
                "SELECT state,branch FROM tickets WHERE id=?",
                [&id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if state == target {
                if target == "assigned" && assigned != branch {
                    return Err(Refused(format!("{id}: assigned to branch {assigned}")));
                }
                return Ok(json!(true));
            }
            if !matches!(
                (state.as_str(), target.as_str()),
                ("queued", "assigned") | ("checkpointed", "merged")
            ) && (target != "dropped" || state == "merged")
            {
                return Err(Refused(format!(
                    "{id}: cannot become {target} from {state}"
                )));
            }
            Ok(json!(false))
        },
        "decide-pipeline-base" => {
            let (id, locked): (String, bool) = serde_json::from_str(request)?;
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
            Ok(json!(base))
        },
        "decide-pipeline-batch" => {
            let [id]: [String; 1] = serde_json::from_str(request)?;
            let ticket=db.query_row("SELECT t.state,b.batch FROM tickets t LEFT JOIN ticket_batch_owners b ON b.ticket=t.id WHERE t.id=?",
                [&id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?))).optional()?;
            Ok(json!(ticket))
        },
        "decide-pipeline-capacity" => {
            let (id, unit, ids, limit): (String, String, Vec<String>, usize) =
                serde_json::from_str(request)?;
            let mut query=db.prepare("SELECT t.id,t.state FROM json_each(?) j JOIN tickets t ON t.id=j.value ORDER BY j.key")?;
            let rows = query
                .query_map([serde_json::to_string(&ids)?], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let assigned = rows
                .iter()
                .filter(|(_, state)| state == "assigned")
                .collect::<Vec<_>>();
            if rows.len() - assigned.len() >= 2 || (!assigned.is_empty() && assigned.len() >= limit)
            {
                let (peer, state) = assigned.first().copied().unwrap_or(&rows[0]);
                return Err(Refused(format!(
                    "{id}: unit {unit} already has {peer} in state {state}"
                )));
            }
            Ok(Value::Null)
        },
        "decide-pipeline-pairs" => {
            let [repo, unit, resume]: [String; 3] = serde_json::from_str(request)?;
            pairs(db, &repo, unit, &resume)
        },
        "decide-pipeline-merge" => {
            let [unit, id, tip]: [String; 3] = serde_json::from_str(request)?;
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
        "decide-pipeline-active" => {
            let (id, unit, bulk): (String, String, bool) = serde_json::from_str(request)?;
            let mut query=db.prepare("SELECT id,state,branch,base,checkpoint FROM tickets WHERE unit=?1 AND state IN ('assigned','checkpointed')
             AND NOT (?2 AND EXISTS(SELECT 1 FROM ticket_batch_owners WHERE ticket=?3)) ORDER BY created_at,id")?;
            let rows = query
                .query_map(rusqlite::params![unit, bulk, id], |row| {
                    Ok(json!({"id":row.get::<_,String>(0)?,"state":row.get::<_,String>(1)?,
                        "branch":row.get::<_,String>(2)?,"base":row.get::<_,String>(3)?,"checkpoint":row.get::<_,String>(4)?}))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json!(rows))
        },
        _ => Err(Refused("unknown pipeline decision".into())),
    }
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
        tickets.push(json!({"unit":unit,"branch":branch,"assigned":state=="assigned","plan":plan,"base":base,"end":end,"peers":peers}));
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
    let result = Command::new("git")
        .args(["-C", repo])
        .args(args)
        .output()
        .map_err(|error| json!({"git":args,"status":-1,"stderr":error.to_string()}))?;
    if !result.status.success() {
        return Err(
            json!({"git":args,"status":result.status.code().unwrap_or(-1),"stderr":String::from_utf8_lossy(&result.stderr)}),
        );
    }
    let tip = String::from_utf8_lossy(&result.stdout)
        .trim_end()
        .to_owned();
    let _ = refs.insert(branch.to_owned(), tip.clone());
    Ok(tip)
}
