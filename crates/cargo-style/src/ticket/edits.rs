//! Apply edits after the caller checks the Git inputs and approval under the ledger lock.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::VecDeque;

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use rusqlite::params;
use serde::Deserialize;
use serde::Serialize;

use super::assignment;
use super::held;
use super::store::Reply;
use super::write_error::WriteError;
use super::write_error::WriteError::Refused;
use crate::facts;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    id:          String,
    revision:    i64,
    recorded_at: String,
    plan:        Option<String>,
    edit:        Edit,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case", deny_unknown_fields)]
enum Edit {
    YieldPath {
        path: String,
    },
    YieldFindings {
        named: Vec<String>,
        paths: BTreeMap<String, Vec<String>>,
    },
    Refuse {
        entries:        Vec<Refusal>,
        decision_rules: Option<BTreeMap<String, String>>,
    },
    Widen(Widening),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Widening {
    paths:    Vec<String>,
    reason:   String,
    by:       String,
    approved: bool,
    allowed:  BTreeSet<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Refusal {
    identity:    String,
    reason:      String,
    disposition: Option<Disposition>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Disposition {
    name:   String,
    line:   i64,
    text:   String,
    kind:   String,
    reason: String,
}

struct Member {
    identity: String,
    rule:     String,
    path:     String,
    proposal: String,
    state:    String,
}

fn members(db: &Connection, id: &str, ids: &str) -> Result<Vec<Member>, WriteError> {
    let mut query = db.prepare(
        "SELECT finding_id,rule,path,proposal,state FROM main.held_findings
        WHERE finding_id=? AND build_ticket=? AND state IN ('filed','waived')",
    )?;
    let mut result = Vec::new();
    for identity in serde_json::from_str::<Vec<String>>(ids)? {
        result.push(query.query_row([&identity, id], |row| {
            Ok(Member {
                identity: row.get(0)?,
                rule:     row.get(1)?,
                path:     row.get(2)?,
                proposal: row.get(3)?,
                state:    row.get(4)?,
            })
        })?);
    }
    Ok(result)
}

pub(super) fn write(db: &Connection, action: &str, input: &str) -> Result<Reply, WriteError> {
    let request: Request = serde_json::from_str(input)?;
    let id = &request.id;
    let now = &request.recorded_at;
    assignment::check_publication(db, id)?;
    let (state,kind,ids,files,revision):(String,String,String,String,i64)=db.query_row(
        "SELECT state,kind,finding_ids,files,(SELECT revision FROM main.ledger_revision) FROM main.tickets WHERE id=?",
        [id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
    if revision != request.revision {
        return Err(Refused(format!("{id}: ledger changed before edit")));
    }
    let proposal = kind == "proposal";
    let assigned = state == "assigned";
    let mut kept = members(db, id, &ids)?;
    let mut released = BTreeSet::new();
    match (action, request.edit) {
        ("yield-path", Edit::YieldPath { path }) if assigned && kind != "structure" => {
            let Some(ids) = yield_path(db, id, now, &path, &files, proposal, &kept)? else {
                return Ok(Reply::Matching);
            };
            released = ids;
        },
        ("yield-findings", Edit::YieldFindings { named, paths }) if assigned && proposal => {
            released = yield_findings(db, id, now, named, &paths, &kept)?;
            if released.is_empty() {
                return Ok(Reply::Matching);
            }
        },
        (
            "refuse",
            Edit::Refuse {
                entries,
                decision_rules,
            },
        ) if proposal && (assigned || state == "checkpointed") => {
            for entry in entries {
                if record_refusal(db, id, now, &entry)? {
                    // Row versions follow the request order for refusals.
                    release_finding(db, id, now, &entry.identity)?;
                    released.insert(entry.identity);
                }
            }
            if released.is_empty() {
                return Ok(Reply::Matching);
            }
            if let Some(rules) = decision_rules {
                check_decisions(db, id, &kept, &released, &rules)?;
            }
        },
        ("widen", Edit::Widen(change))
            if proposal && (assigned || state == "checkpointed" || state == "queued") =>
        {
            if !widen(db, id, now, change)? {
                return Ok(Reply::Matching);
            }
        },
        _ => return Err(Refused(format!("{id}: invalid {action} from {state}"))),
    }
    if !released.is_empty() {
        release_members(db, id, now, action, &mut kept, &released)?;
    }
    if action != "refuse" && state != "queued" {
        assignment::save(
            db,
            id,
            request
                .plan
                .as_deref()
                .ok_or_else(|| Refused(format!("{id}: missing reservation")))?,
        )?;
    }
    Ok(Reply::Applied)
}

fn widen(db: &Connection, id: &str, now: &str, change: Widening) -> Result<bool, WriteError> {
    let Widening {
        paths,
        reason,
        by,
        approved,
        allowed,
    } = change;
    let reason = reason.trim();
    let by = by.trim();
    if reason.is_empty() || by.is_empty() {
        return Err(Refused(format!("{id}: missing reason or author")));
    }
    let mut added = false;
    for path in paths {
        let previous: Option<String> = db
            .query_row(
                "SELECT reason FROM main.ticket_widened_paths WHERE ticket=? AND path=?",
                [id, &path],
                |r| r.get(0),
            )
            .optional()?;
        if previous.as_deref() == Some(reason) {
            continue;
        }
        if previous.is_some()
            || !approved
            || allowed.contains(&path)
            || path.contains(['\r', '\n'])
            || path.split('/').any(|part| matches!(part, "" | "." | ".."))
        {
            return Err(Refused(format!("{id}: cannot widen to {path}")));
        }
        db.execute(
            "INSERT INTO main.ticket_widened_paths VALUES(?,?,?,?,?)",
            params![id, path, reason, by, now],
        )?;
        added = true;
    }
    Ok(added)
}

fn yield_path(
    db: &Connection,
    id: &str,
    now: &str,
    path: &str,
    files: &str,
    proposal: bool,
    kept: &[Member],
) -> Result<Option<BTreeSet<String>>, WriteError> {
    let mut released = BTreeSet::new();
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.ticket_yields WHERE ticket=? AND path=?)",
        [id, path],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(None);
    }
    if proposal {
        released.extend(
            kept.iter()
                .filter(|m| m.path == path)
                .map(|m| m.identity.clone()),
        );
        if released.is_empty() || released.len() == kept.len() {
            return Err(Refused(format!("{id}: invalid path yield")));
        }
    } else if !serde_json::from_str::<Vec<String>>(files)?
        .iter()
        .any(|file| file == path)
    {
        return Err(Refused(format!("{id}: path outside ticket")));
    }
    remove_judgments(db, id, now, path)?;
    db.execute(
        "INSERT INTO main.ticket_yields VALUES(?,?,?)",
        [id, path, now],
    )?;
    Ok(Some(released))
}

/// Remove the judgments of the ticket at this path, so the path is read again.
/// The findings stay, and each finding that such a judgment withdrew opens first.
fn remove_judgments(db: &Connection, id: &str, now: &str, path: &str) -> Result<(), WriteError> {
    let judgments = db
        .prepare("SELECT id FROM main.judgments WHERE ticket=? AND path=?")?
        .query_map([id, path], |row| row.get(0))?
        .collect::<Result<Vec<i64>, _>>()?;
    for judgment in judgments {
        held::open_withdrawn_by(db, judgment, now)?;
        db.execute("DELETE FROM main.judgments WHERE id=?", [judgment])?;
    }
    Ok(())
}

fn yield_findings(
    db: &Connection,
    id: &str,
    now: &str,
    named: Vec<String>,
    paths: &BTreeMap<String, Vec<String>>,
    kept: &[Member],
) -> Result<BTreeSet<String>, WriteError> {
    let mut released = BTreeSet::new();
    let mut pending = Vec::new();
    for identity in named {
        if !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM main.ticket_finding_yields WHERE ticket=? AND finding_id=?)",
            [id, &identity],
            |r| r.get::<_, bool>(0),
        )? {
            pending.push(identity);
        }
    }
    if pending.is_empty() {
        return Ok(released);
    }
    for (identity, reason) in closure(
        kept.iter().map(|member| member.identity.as_str()),
        pending,
        paths,
    )? {
        db.execute(
            "INSERT INTO main.ticket_finding_yields VALUES(?,?,?,?)",
            [id, &identity, &reason, now],
        )?;
        released.insert(identity);
    }
    if released.len() == kept.len() {
        return Err(Refused(format!("{id}: cannot yield all findings")));
    }
    Ok(released)
}

fn release_finding(db: &Connection, id: &str, now: &str, identity: &str) -> Result<(), WriteError> {
    if db.execute(
        "UPDATE main.held_findings SET build_ticket='',updated_at=?
         WHERE finding_id=? AND build_ticket=? AND state IN ('filed','waived')",
        [now, identity, id],
    )? != 1
    {
        return Err(Refused(format!("{identity}: owner changed")));
    }
    Ok(())
}

fn release_members(
    db: &Connection,
    id: &str,
    now: &str,
    action: &str,
    kept: &mut Vec<Member>,
    released: &BTreeSet<String>,
) -> Result<(), WriteError> {
    if action != "refuse" {
        for identity in released {
            release_finding(db, id, now, identity)?;
        }
    }
    let count = kept.len();
    kept.retain(|m| !released.contains(&m.identity));
    if kept.len() + released.len() != count {
        return Err(Refused(format!("{id}: unknown finding")));
    }
    let remaining: Vec<_> = kept.iter().map(|m| &m.identity).collect();
    db.execute(
        "UPDATE main.tickets SET finding_ids=?,updated_at=? WHERE id=?",
        params![facts::spaced_python_json(&remaining)?, now, id],
    )?;
    trim_decisions(db, id, kept)?;
    if action != "refuse" {
        trim_rules(db, id, kept)?;
    }
    Ok(())
}

fn check_decisions(
    db: &Connection,
    id: &str,
    kept: &[Member],
    released: &BTreeSet<String>,
    rules: &BTreeMap<String, String>,
) -> Result<(), WriteError> {
    let mut query = db.prepare("SELECT proposal FROM main.ticket_proposals WHERE ticket=?")?;
    for issue in query.query_map([id], |r| r.get::<_, String>(0))? {
        let issue = issue?;
        if !kept.iter().any(|m| {
            !released.contains(&m.identity)
                && m.state == "filed"
                && m.proposal == issue
                && rules.get(&issue).map(String::as_str)
                    == Some(m.rule.strip_suffix("#uncovered").unwrap_or(&m.rule))
        }) {
            return Err(Refused(format!(
                "{issue}: no remaining finding of the decision rule"
            )));
        }
    }
    Ok(())
}

pub(super) fn closure<'a>(
    members: impl Iterator<Item = &'a str>,
    named: Vec<String>,
    paths: &BTreeMap<String, Vec<String>>,
) -> Result<Vec<(String, String)>, WriteError> {
    let mut index: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut members_by_id = BTreeSet::new();
    for member in members {
        members_by_id.insert(member);
        for path in paths
            .get(member)
            .ok_or_else(|| Refused("missing edit paths".into()))?
        {
            index.entry(path).or_default().push(member);
        }
    }
    let mut queue = VecDeque::new();
    let mut seen = BTreeSet::new();
    for identity in named {
        if !members_by_id.contains(identity.as_str()) {
            return Err(Refused(format!("unknown finding {identity}")));
        }
        if seen.insert(identity.clone()) {
            queue.push_back((identity, "named".into()));
        }
    }
    let mut result = Vec::new();
    while let Some((identity, reason)) = queue.pop_front() {
        for path in &paths[&identity] {
            for peer in index.remove(path.as_str()).unwrap_or_default() {
                if seen.insert(peer.to_owned()) {
                    queue.push_back((peer.to_owned(), format!("coupled through {path}")));
                }
            }
        }
        result.push((identity, reason));
    }
    Ok(result)
}

/// Keep only the decisions with a filed finding, and select a new primary decision when necessary.
fn trim_decisions(db: &Connection, id: &str, kept: &[Member]) -> Result<(), WriteError> {
    let issues: BTreeSet<_> = kept
        .iter()
        .filter(|m| m.state == "filed")
        .map(|m| &m.proposal)
        .collect();
    let primary: String =
        db.query_row("SELECT proposal FROM main.tickets WHERE id=?", [id], |r| {
            r.get(0)
        })?;
    db.execute("DELETE FROM main.ticket_proposals WHERE ticket=? AND proposal NOT IN (SELECT value FROM json_each(?))",params![id,serde_json::to_string(&issues)?])?;
    if !issues.contains(&primary) {
        let issue = issues
            .first()
            .ok_or_else(|| Refused(format!("{id}: missing decision")))?;
        db.execute(
            "UPDATE main.tickets SET proposal=? WHERE id=?",
            [issue.as_str(), id],
        )?;
    }
    Ok(())
}

/// Keep only the rules that a remaining finding has.
fn trim_rules(db: &Connection, id: &str, kept: &[Member]) -> Result<(), WriteError> {
    let rules: BTreeSet<_> = kept.iter().map(|m| &m.rule).collect();
    let (names, pins): (String, String) = db.query_row(
        "SELECT rules,rule_blobs FROM main.tickets WHERE id=?",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut names: Vec<String> = serde_json::from_str(&names)?;
    let mut pins: BTreeMap<String, String> = serde_json::from_str(&pins)?;
    names.retain(|rule| rules.contains(rule));
    pins.retain(|rule, _| rules.contains(rule));
    db.execute(
        "UPDATE main.tickets SET rules=?,rule_blobs=? WHERE id=?",
        params![
            facts::spaced_python_json(&names)?,
            facts::spaced_python_json(&pins)?,
            id
        ],
    )?;
    Ok(())
}

fn record_refusal(
    db: &Connection,
    id: &str,
    now: &str,
    entry: &Refusal,
) -> Result<bool, WriteError> {
    let identity = &entry.identity;
    if entry.reason.trim().is_empty() {
        return Err(Refused("missing refusal reason".into()));
    }
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.bulk_refusals WHERE ticket=? AND finding_id=?)",
        [id, identity],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(false);
    }
    if let Some(d) = &entry.disposition {
        save_disposition(db, identity, d)?;
    }
    db.execute(
        "INSERT INTO main.bulk_refusals VALUES(?,?,?,?)",
        params![identity, id, entry.reason, now],
    )?;
    Ok(true)
}

pub(super) fn save_disposition(
    db: &Connection,
    identity: &str,
    d: &Disposition,
) -> Result<(), WriteError> {
    if !matches!(d.kind.as_str(), "blocked" | "unproved") {
        return Err(Refused("invalid rename disposition".into()));
    }
    db.execute("INSERT INTO main.rename_dispositions(finding_id,name,line,text,kind,reason) VALUES(?,?,?,?,?,?)
            ON CONFLICT(finding_id) DO UPDATE SET name=excluded.name,line=excluded.line,text=excluded.text,
            kind=excluded.kind,reason=excluded.reason WHERE name!=excluded.name OR line!=excluded.line
            OR text!=excluded.text OR kind!=excluded.kind OR reason!=excluded.reason",
            params![identity,d.name,d.line,d.text,d.kind,d.reason])?;
    Ok(())
}
