//! Plan whole test file moves and restore unrelated items from older moves.

mod destinations;

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::error::Error;
use std::path::Path;

use regex::Regex;
use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use serde_json::Value;
use serde_json::json;
use sha2::Digest as _;
use sha2::Sha256;

use self::destinations::Destination;
use crate::facts;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::ledger_read::LedgerRevision;
use crate::rule_snapshot;
use crate::rule_snapshot::Family;
use crate::rule_snapshot::RuleFamily;
use crate::sites::Catalog;

struct Member {
    id:          String,
    description: String,
    filed:       bool,
    pin:         String,
    anchor:      String,
}

fn lead(members: &[Member]) -> Option<&Member> {
    members
        .iter()
        .find(|member| member.filed)
        .or_else(|| members.first())
}

fn file_names() -> Result<Regex, regex::Error> { Regex::new(r"[A-Za-z0-9_./-]*[A-Za-z0-9_]\.rs\b") }

fn names(path: &str, name: &str) -> bool {
    path.strip_suffix(name)
        .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('/'))
}

fn moves(files: &Regex, description: &str, path: &str, destination: &str) -> bool {
    let mut found = false;
    for name in files.find_iter(description) {
        if names(destination, name.as_str()) {
            found = true;
        } else if !names(path, name.as_str()) {
            return false;
        }
    }
    found
}

pub(super) fn fold(
    db: &Connection,
    repo: &Path,
    id: Option<&str>,
) -> Result<Value, Box<dyn Error>> {
    let catalog = Catalog::read(repo)?;
    let mut statement=db.prepare("SELECT rule,path,finding_id,text||char(10)||after,state,rule_blob,anchor_commit
        FROM held_findings WHERE state IN ('unfiled','filed') AND build_ticket='' AND path LIKE '%_tests.rs'
        AND (?1 IS NULL OR (rule,path) IN (SELECT rule,path FROM held_findings WHERE finding_id=?1 AND build_ticket='' AND substr(path,-9)='_tests.rs'))
        ORDER BY created_at,finding_id")?;
    let mut rows = statement.query([id])?;
    let mut order = Vec::new();
    let mut groups = HashMap::<_, Vec<Member>>::new();
    while let Some(row) = rows.next()? {
        let rule: String = row.get(0)?;
        if !catalog
            .rule(rule_snapshot::base_rule(&rule))
            .is_ok_and(|entry| entry.policy.family == RuleFamily::Known(Family::Modules))
        {
            continue;
        }
        let key = (rule, row.get::<_, String>(1)?);
        let group = groups.entry(key.clone()).or_insert_with(|| {
            order.push(key);
            Vec::new()
        });
        group.push(Member {
            id:          row.get(2)?,
            description: row.get(3)?,
            filed:       row.get::<_, String>(4)? == "filed",
            pin:         row.get(5)?,
            anchor:      row.get(6)?,
        });
    }
    let files = file_names()?;
    let mut source = FindingSource::open(repo)?;
    let mut cache = HashMap::new();
    let mut folds = Vec::new();
    for key in order {
        let Some(mut members) = groups.remove(&key) else {
            continue;
        };
        let (rule, path) = key;
        let Some(first) = lead(&members) else {
            continue;
        };
        let anchor = resolve(&mut source, &first.anchor)?;
        if !cache.contains_key(&anchor) {
            let choices = destinations::read(&mut source, &anchor)?;
            cache.insert(anchor.clone(), choices);
        }
        let Some(destination) = cache[&anchor].get(&path) else {
            continue;
        };
        members.retain(|member| moves(&files, &member.description, &path, &destination.path));
        if let Some(first) = lead(&members) {
            let anchor = if first.anchor.is_empty() {
                resolve(&mut source, "")?
            } else {
                first.anchor.clone()
            };
            if let Some(plan) = plan(db, &rule, &path, destination, &anchor, first, &members)? {
                folds.push(plan);
            }
        }
    }
    Ok(json!({"revision":LedgerRevision::read(db)?,"folds":folds}))
}

fn resolve(source: &mut FindingSource<'_>, anchor: &str) -> Result<String, Box<dyn Error>> {
    let revision = if anchor.is_empty() { "HEAD" } else { anchor };
    let CommitResolution::Resolved(commit) = source.resolve_commit(revision)? else {
        return Err(format!("cannot resolve test file commit {revision:?}").into());
    };
    Ok(commit.clone())
}

fn plan(
    db: &Connection,
    rule: &str,
    path: &str,
    destination: &Destination,
    anchor: &str,
    first: &Member,
    members: &[Member],
) -> Result<Option<Value>, Box<dyn Error>> {
    let Destination {
        path: owner,
        module,
    } = destination;
    let fields = serde_json::to_string(&[
        rule,
        path,
        "test-file-move",
        owner,
        module,
        &first.pin,
        anchor,
    ])?;
    let digest = Sha256::digest(facts::python_ascii_json(&fields)?);
    let identity = facts::hexadecimal(&digest[..8]);
    let state: Option<String> = db
        .query_row(
            "SELECT state FROM held_findings WHERE finding_id=?",
            [&identity],
            |row| row.get(0),
        )
        .optional()?;
    if state.is_some_and(|value| !matches!(value.as_str(), "unfiled" | "filed"))
        || members.len() == 1 && first.id == identity
    {
        return Ok(None);
    }
    let text = format!("Move the whole file {path} into the inline {module} module in {owner}.");
    let before = format!("The whole test file {path} is a separate sibling module.");
    let after = format!(
        "{text} Replace its external module declaration. Keep all items, imports, attributes and comments. Remove the sibling file."
    );
    Ok(Some(
        json!({"identity":identity,"first":first.id,"anchor":anchor,"text":text,"before":before,"after":after,
        "members":members.iter().map(|member|&member.id).collect::<Vec<_>>() }),
    ))
}

pub(super) fn unfold(db: &Connection) -> Result<Value, Box<dyn Error>> {
    let files = file_names()?;
    let pattern = Regex::new(r"^Move the whole file \S+ into the inline \S+ module in (\S+)\.$")?;
    let mut statement=db.prepare("SELECT f.finding_id,f.rule,f.state,f.text,m.finding_id,m.path,m.text||char(10)||m.after,m.proposal
        FROM held_findings m JOIN held_findings f ON f.finding_id=m.duplicate_of
        WHERE m.state='withdrawn' AND f.text LIKE 'Move the whole file %' AND f.state!='built'
        AND NOT EXISTS(SELECT 1 FROM rule_body_withdrawals WHERE finding_id=m.finding_id)
        AND NOT EXISTS(SELECT 1 FROM fold_withdrawals WHERE finding_id=m.finding_id)
        ORDER BY m.created_at,m.finding_id")?;
    let mut rows = statement.query([])?;
    let mut counts = BTreeMap::<String, [usize; 4]>::new();
    let mut order = Vec::new();
    let mut groups = HashMap::new();
    while let Some(row) = rows.next()? {
        let text: String = row.get(3)?;
        let Some(captures) = pattern.captures(&text) else {
            continue;
        };
        let id: String = row.get(0)?;
        let rule: String = row.get(1)?;
        let state: String = row.get(2)?;
        let (_, _, kept, failed) = groups.entry(id.clone()).or_insert_with(|| {
            order.push(id);
            (rule, state, false, Vec::new())
        });
        if moves(
            &files,
            &row.get::<_, String>(6)?,
            &row.get::<_, String>(5)?,
            &captures[1],
        ) {
            *kept = true;
        } else {
            failed.push((
                row.get::<_, String>(4)?,
                !row.get::<_, String>(7)?.is_empty(),
            ));
        }
    }
    let mut restored = Vec::new();
    let mut withdrawn = Vec::new();
    for id in order {
        let Some((rule, state, kept, failed)) = groups.remove(&id) else {
            continue;
        };
        let count = counts.entry(rule).or_default();
        for (member, filed) in failed {
            restored.push(member);
            count[usize::from(filed)] += 1;
        }
        if kept {
            count[2] += 1;
        } else if matches!(state.as_str(), "filed" | "unfiled") {
            withdrawn.push(id);
            count[3] += 1;
        }
    }
    let rules = counts
        .into_iter()
        .map(|(rule, [unfiled, filed, kept, removed])| {
            json!({"rule":rule,"restored_unfiled":unfiled,
        "restored_filed":filed,"folds_kept":kept,"folds_withdrawn":removed})
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"revision":LedgerRevision::read(db)?,"rules":rules,"restored":restored,"withdrawn":withdrawn}),
    )
}
