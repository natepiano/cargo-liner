//! Select the manifests, workspace members and Rust paths of a ledger tip.
#[path = "workspace.rs"]
mod workspace;
use std::collections::HashMap;

use serde_json::Value;
use serde_json::json;
use workspace::FilePattern;
use workspace::Manifest;

use super::WriteError;
use crate::paths::under;

const CONFIG: [&str; 3] = [".claude/config/berth.toml", "rustfmt.toml", ".rustfmt.toml"];

pub(crate) fn owner<'a>(dirs: &'a [String], path: &str) -> &'a str {
    dirs.iter()
        .find(|d| under(path, d))
        .map_or(".", String::as_str)
}

pub(super) fn decide(action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "decide-rule-tree-owners" => {
            let (dirs, paths): (Vec<String>, Vec<String>) = serde_json::from_str(request)?;
            Ok(json!(
                paths
                    .iter()
                    .map(|path| owner(&dirs, path))
                    .collect::<Vec<_>>()
            ))
        },
        "decide-rule-tree-owner" => {
            let (dirs, path): (Vec<String>, String) = serde_json::from_str(request)?;
            Ok(json!(owner(&dirs, &path)))
        },
        "decide-rule-tree-crate" => {
            let (dirs, paths, selected): (Vec<String>, Vec<String>, String) =
                serde_json::from_str(request)?;
            Ok(json!(
                paths
                    .iter()
                    .filter(|path| owner(&dirs, path) == selected)
                    .collect::<Vec<_>>()
            ))
        },
        "decide-rule-tree-inputs" => {
            let [paths]: [Vec<String>; 1] = serde_json::from_str(request)?;
            Ok(json!(
                paths
                    .iter()
                    .filter(|p| p.rsplit('/').next() == Some("Cargo.toml")
                        || CONFIG.contains(&p.as_str()))
                    .collect::<Vec<_>>()
            ))
        },
        "decide-rule-tree-ignore" => {
            let [items]: [Vec<(String, Value)>; 1] = serde_json::from_str(request)?;
            let mut patterns = Vec::new();
            for (key, value) in &items {
                if matches!(
                    key.as_str(),
                    "ignore"
                        | "ignored"
                        | "exclude"
                        | "excludes"
                        | "ignored_paths"
                        | "ignore_paths"
                ) {
                    patterns.extend(strings(value));
                }
            }
            Ok(json!(patterns))
        },
        "decide-rule-tree-files" => {
            let (mut paths, patterns): (Vec<String>, Vec<String>) = serde_json::from_str(request)?;
            let ignore = Ignore::new(patterns)?;
            paths.retain(|path| path.ends_with(".rs") && !ignore.matches(path));
            paths.sort();
            Ok(json!(paths))
        },
        "decide-rule-tree-ignored" => {
            let (path, patterns): (String, Vec<String>) = serde_json::from_str(request)?;
            Ok(json!(Ignore::new(patterns)?.matches(&path)))
        },
        "decide-rule-tree-members" => {
            let (paths, tables): (Vec<String>, HashMap<String, Value>) =
                serde_json::from_str(request)?;
            members(&paths, tables)
        },
        _ => Err(WriteError::Refused("unknown inventory request".into())),
    }
}

fn strings(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

pub(crate) struct Ignore(Vec<(String, FilePattern)>);
impl Ignore {
    pub(crate) fn new(patterns: Vec<String>) -> Result<Self, WriteError> {
        let mut rules = Vec::new();
        for pattern in patterns {
            let compile =
                |raw| FilePattern::new(raw).map_err(|error| WriteError::Refused(error.to_string()));
            let prefix = pattern.trim_end_matches('/').to_owned();
            if let Some(short) = pattern.strip_prefix("**/") {
                rules.push((prefix.clone(), compile(short)?));
            }
            rules.push((prefix, compile(&pattern)?));
        }
        Ok(Self(rules))
    }
    pub(crate) fn matches(&self, path: &str) -> bool {
        path.rsplit_once('/')
            .is_some_and(|(dir, _)| dir.split('/').any(|part| part == "vendor"))
            || self
                .0
                .iter()
                .any(|(dir, pattern)| under(path, dir) || pattern.matches(path))
    }
}

impl Manifest for Value {
    fn child(&self, key: &str) -> Option<&Self> { self.get(key).filter(|item| item.is_object()) }
    fn text(&self, key: &str) -> Option<&str> { self[key].as_str() }
    fn inherited(&self) -> bool { self["workspace"] == true }
    fn tables(&self) -> impl Iterator<Item = (&str, &Self)> {
        self.as_object()
            .into_iter()
            .flatten()
            .filter(|(_, value)| value.is_object())
            .map(|(name, table)| (name.as_str(), table))
    }
    fn patterns(&self, key: &str) -> impl Iterator<Item = &str> { strings(&self[key]) }
}

fn members(paths: &[String], mut tables: HashMap<String, Value>) -> Result<Value, WriteError> {
    let directories = paths
        .iter()
        .filter(|path| !CONFIG.contains(&path.as_str()))
        .map(|path| path.rsplit_once('/').map_or(".", |(dir, _)| dir));
    if paths.iter().any(|path| path == "Cargo.toml") && !tables.contains_key("Cargo.toml") {
        return Ok(json!({"read":["Cargo.toml"]}));
    }
    let root = tables.remove("Cargo.toml").unwrap_or(Value::Null);
    let mut read = Vec::new();
    let members = workspace::members(
        &root,
        directories,
        |dir| {
            let path = format!("{dir}/Cargo.toml");
            match tables.remove(&path) {
                Some(table) => Ok(table),
                None => {
                    read.push(path);
                    Ok(Value::Null)
                },
            }
        },
        |_, error| WriteError::Refused(error.to_string()),
    )?;
    if !read.is_empty() {
        return Ok(json!({"read":read}));
    }
    let dirs = members
        .into_iter()
        .map(|(directory, _)| directory)
        .collect::<Vec<_>>();
    let configs = CONFIG
        .into_iter()
        .filter(|config| paths.iter().any(|p| p == config))
        .collect::<Vec<_>>();
    Ok(json!({"directories":dirs,"configs":configs}))
}
