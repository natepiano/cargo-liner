//! Check whole file moves on the connection that owns the transaction.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::error::Error;

use regex::Regex;
use rusqlite::Connection;
use serde_json::Value;
use serde_json::json;

pub(super) fn file_names() -> Result<Regex, regex::Error> {
    Regex::new(r"[A-Za-z0-9_./-]*[A-Za-z0-9_]\.rs\b")
}

fn names(path: &str, name: &str) -> bool {
    path.strip_suffix(name)
        .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('/'))
}

pub(super) fn moves(files: &Regex, description: &str, path: &str, destination: &str) -> bool {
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

pub(super) fn plan(db: &Connection) -> Result<Value, Box<dyn Error>> {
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
    Ok(json!({"rules":rules,"restored":restored,"withdrawn":withdrawn}))
}
