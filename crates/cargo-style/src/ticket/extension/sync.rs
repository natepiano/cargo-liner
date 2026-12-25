//! Record a sync and the units that need its result.

use std::collections::HashSet;
use std::process::Command;

use rusqlite::Connection;
use rusqlite::params;
use serde_json::Value;
use serde_json::json;

use super::paths::OpenTicketReservations;
use super::store::Reply;
use super::write_error::WriteError;
use super::write_error::WriteError::Refused;

pub(super) fn write(db: &Connection, action: &str, input: &str) -> Result<Reply, WriteError> {
    match action {
        "set-tip" => {
            let [commit, branch, now]: [String; 3] = serde_json::from_str(input)?;
            db.execute(
                "INSERT INTO sync(id,tip,style_branch,synced_at) VALUES (1,?,?,?)
                 ON CONFLICT(id) DO UPDATE SET tip=excluded.tip,
                 style_branch=COALESCE(NULLIF(excluded.style_branch,''),sync.style_branch),
                 synced_at=excluded.synced_at",
                params![commit, branch, now],
            )?;
        },
        "wait-sync" => {
            let wait: [String; 3] = serde_json::from_str(input)?;
            db.execute(
                "INSERT INTO sync_waits VALUES (?,?,?) ON CONFLICT(unit) DO NOTHING",
                wait,
            )?;
        },
        "clear-sync" => {
            let unit: [String; 1] = serde_json::from_str(input)?;
            db.execute("DELETE FROM sync_waits WHERE unit=?", unit)?;
        },
        "ack-sync" => {
            let wait: [String; 2] = serde_json::from_str(input)?;
            db.execute("DELETE FROM sync_waits WHERE unit=? AND token=?", wait)?;
        },
        _ => return Err(WriteError::Refused("unknown sync operation".into())),
    }
    Ok(Reply::Applied)
}

pub(super) fn plan(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let (repo, tip, branch, ensure): (String, String, Option<String>, bool) =
        serde_json::from_str(input)?;
    let branch = branch.map(|name| {
        format!(
            "refs/heads/{}",
            name.strip_prefix("refs/heads/").unwrap_or(&name)
        )
    });
    let matches = ensure
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync WHERE id=1 AND tip=? AND style_branch=?)",
            params![tip, branch],
            |row| row.get::<_, bool>(0),
        )?;
    let commit = if matches {
        None
    } else {
        match git_read(
            &repo,
            &["rev-parse", "--verify", &format!("{tip}^{{commit}}")],
        ) {
            Ok(commit) => Some(commit),
            Err(error) => return Ok(error),
        }
    };
    if let Some(name) = &branch
        && let Err(error) = git_read(&repo, &["check-ref-format", name])
    {
        return Ok(error);
    }
    let Some(commit) = commit else {
        return Ok(Value::Null);
    };
    let revision: i64 = db.query_row(
        "SELECT revision FROM ledger_revision WHERE id=1",
        [],
        |row| row.get(0),
    )?;
    let version: i64 = db.query_row("PRAGMA data_version", [], |row| row.get(0))?;
    let updates = updates(db, &repo, &commit)?;
    Ok(json!([commit, branch, revision, version, updates]))
}

fn updates(db: &Connection, repo: &str, commit: &str) -> Result<Value, WriteError> {
    let mut query = db.prepare(
        "SELECT t.id,t.unit,r.plan FROM tickets t LEFT JOIN ticket_reservations r ON r.ticket=t.id
         WHERE t.state IN ('assigned','checkpointed') ORDER BY t.created_at,t.id",
    )?;
    let mut rows = query.query([])?;
    let mut plans = Vec::new();
    let mut held = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let unit: String = row.get(1)?;
        let encoded: String = row
            .get::<_, Option<String>>(2)?
            .ok_or_else(|| Refused(format!("{id}: missing saved reservation")))?;
        let plan: Value = serde_json::from_str(&encoded)?;
        let paths: Vec<(String, String)> = serde_json::from_value(plan["paths"].clone())?;
        held.push((
            id,
            unit,
            OpenTicketReservations {
                paths: paths.into_iter().map(|(path, _)| path).collect(),
                roots: serde_json::from_value(plan["roots"].clone())?,
            },
        ));
        plans.push(plan);
    }
    let mut updates = Vec::new();
    let mut attributes = None;
    for (index, plan) in plans.iter().enumerate() {
        let names: Vec<String> = serde_json::from_value(plan["names"].clone())?;
        let mut found = if names.is_empty() {
            HashSet::new()
        } else {
            references(repo, commit, &names, true)?
        };
        if plan["attributes"] == true {
            if attributes.is_none() {
                attributes = Some(references(repo, commit, &["path".into()], false)?);
            }
            found.extend(attributes.iter().flatten().cloned());
        }
        if found.is_empty() {
            continue;
        }
        let (id, unit, previous) = &held[index];
        let added = found
            .iter()
            .filter(|path| !previous.contains(path))
            .cloned()
            .collect();
        for (holder, owner, other) in &held {
            if owner != unit {
                let overlap = other.overlaps(&added, &[]);
                if !overlap.is_empty() {
                    return Ok(json!({"overlap":[holder,overlap]}));
                }
            }
        }
        let mut entries: HashSet<(String, String)> = serde_json::from_value(plan["paths"].clone())?;
        let count = entries.len();
        entries.extend(
            found
                .iter()
                .map(|path| (path.clone(), "reference update".to_owned())),
        );
        if entries.len() != count {
            let mut revised_plan = plan.clone();
            revised_plan["paths"] = json!(entries);
            updates.push(json!([id, revised_plan]));
        }
        held[index].2.paths.extend(found);
    }
    Ok(Value::Array(updates))
}

fn references(
    repo: &str,
    commit: &str,
    names: &[String],
    markdown: bool,
) -> Result<HashSet<String>, WriteError> {
    let mut git = Command::new("git");
    git.args(["-C", repo, "grep", "-l", "-z", "-w", "-F"]);
    for name in names {
        git.args(["-e", name]);
    }
    git.args([commit, "--", "*.rs"]);
    if markdown {
        git.arg("*.md");
    }
    let result = git.output().map_err(|error| Refused(error.to_string()))?;
    if !result.status.success() && (result.status.code() != Some(1) || !result.stderr.is_empty()) {
        return Err(Refused(
            String::from_utf8_lossy(&result.stderr).into_owned(),
        ));
    }
    let text = String::from_utf8(result.stdout).map_err(|error| Refused(error.to_string()))?;
    Ok(text
        .split_terminator('\0')
        .filter_map(|entry| entry.split_once(':').map(|(_, path)| path.to_owned()))
        .collect())
}

pub(super) fn git_read(repo: &str, args: &[&str]) -> Result<String, Value> {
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
    Ok(tip)
}
