//! Plan whole test file moves and restore unrelated items from older moves.

mod destinations;

use std::collections::HashMap;
use std::error::Error;
use std::path::Path;

use rusqlite::Connection;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use sha2::Digest as _;
use sha2::Sha256;

use self::destinations::Destination;
use super::fold;
use super::fold::Member;
use super::reads;
use super::unfold;
use crate::facts;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::rule_snapshot;
use crate::rule_snapshot::Family;
use crate::rule_snapshot::RuleFamily;
use crate::sites::Catalog;
use crate::support::digest_encoding;

fn lead(members: &[Member]) -> Option<&Member> {
    members
        .iter()
        .find(|member| member.filed)
        .or_else(|| members.first())
}

pub(super) fn fold(
    db: &Connection,
    repo: &Path,
    id: Option<&str>,
) -> Result<Value, Box<dyn Error>> {
    let members = fold::members(db, id)?;
    let mut reply = from_members(repo, members, Families::Catalog, |identity| {
        fold::available(db, identity)
    })?;
    reply["revision"] = json!(reads::revision(db)?);
    Ok(reply)
}

#[derive(Default, Deserialize)]
#[serde(untagged)]
pub(super) enum Families {
    Supplied(HashMap<String, RuleFamily>),
    #[default]
    Catalog,
}

pub(super) fn from_members(
    repo: &Path,
    mut rows: Vec<Member>,
    families: Families,
    available: impl Fn(&str) -> rusqlite::Result<bool>,
) -> Result<Value, Box<dyn Error>> {
    match families {
        Families::Supplied(map) => {
            rows.retain(|member| {
                map.get(rule_snapshot::base_rule(&member.rule))
                    == Some(&RuleFamily::Known(Family::Modules))
            });
        },
        Families::Catalog => {
            let catalog = Catalog::read(repo)?;
            rows.retain(|member| {
                catalog
                    .rule(rule_snapshot::base_rule(&member.rule))
                    .is_ok_and(|entry| entry.policy.family == RuleFamily::Known(Family::Modules))
            });
        },
    }
    let mut order = Vec::new();
    let mut groups = HashMap::<_, Vec<Member>>::new();
    for member in rows {
        let key = (member.rule.clone(), member.path.clone());
        let group = groups.entry(key.clone()).or_insert_with(|| {
            order.push(key);
            Vec::new()
        });
        group.push(member);
    }
    let files = unfold::file_names()?;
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
        members
            .retain(|member| unfold::moves(&files, &member.description, &path, &destination.path));
        if let Some(first) = lead(&members) {
            let anchor = if first.anchor.is_empty() {
                resolve(&mut source, "")?
            } else {
                first.anchor.clone()
            };
            if let Some(plan) = plan(
                &available,
                &rule,
                &path,
                destination,
                &anchor,
                first,
                &members,
            )? {
                folds.push(plan);
            }
        }
    }
    Ok(json!({"folds":folds}))
}

fn resolve(source: &mut FindingSource<'_>, anchor: &str) -> Result<String, Box<dyn Error>> {
    let revision = if anchor.is_empty() { "HEAD" } else { anchor };
    let CommitResolution::Resolved(commit) = source.resolve_commit(revision)? else {
        return Err(format!("cannot resolve test file commit {revision:?}").into());
    };
    Ok(commit.clone())
}

fn plan(
    available: impl Fn(&str) -> rusqlite::Result<bool>,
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
    let identity = digest_encoding::hexadecimal(&digest[..8]);
    if !available(&identity)? || members.len() == 1 && first.id == identity {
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
    let mut reply = unfold::plan(db)?;
    reply["revision"] = json!(reads::revision(db)?);
    Ok(reply)
}
