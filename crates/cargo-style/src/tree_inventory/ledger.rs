//! Select the manifests, workspace members and Rust paths of a ledger tip.
use std::cmp::Reverse;
use std::collections::HashMap;
use std::collections::HashSet;

use regex::Regex;
use serde_json::Value;
use serde_json::json;

use super::WriteError;
use crate::paths::under;

const CONFIG: [&str; 3] = [".claude/config/berth.toml", "rustfmt.toml", ".rustfmt.toml"];

fn owner<'a>(dirs: &'a [String], path: &str) -> &'a str {
    dirs.iter()
        .find(|d| under(path, d))
        .map_or(".", String::as_str)
}

pub(super) fn decide(action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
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
            members(&paths, &tables)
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

struct Ignore(Vec<(String, Regex)>);
impl Ignore {
    fn new(patterns: Vec<String>) -> Result<Self, WriteError> {
        let mut rules = Vec::new();
        for pattern in patterns {
            let mut expression = String::from(r"(?s)\A(?:");
            push_fnmatch(&mut expression, &pattern);
            if let Some(short) = pattern.strip_prefix("**/") {
                expression.push('|');
                push_fnmatch(&mut expression, short);
            }
            expression.push_str(r")\z");
            rules.push((
                pattern.trim_end_matches('/').to_owned(),
                compile(&expression)?,
            ));
        }
        Ok(Self(rules))
    }
    fn matches(&self, path: &str) -> bool {
        path.rsplit_once('/')
            .is_some_and(|(dir, _)| dir.split('/').any(|part| part == "vendor"))
            || self
                .0
                .iter()
                .any(|(dir, pattern)| under(path, dir) || pattern.is_match(path))
    }
}

fn compile(pattern: &str) -> Result<Regex, WriteError> {
    Regex::new(pattern).map_err(|error| WriteError::Refused(error.to_string()))
}

enum Part {
    Recursive,
    Name(Regex),
}
fn patterns(value: &Value) -> Result<Vec<Vec<Part>>, WriteError> {
    strings(value)
        .filter(|pattern| !pattern.starts_with('/'))
        .map(|pattern| {
            parts(pattern)
                .map(|part| {
                    if part == "**" {
                        return Ok(Part::Recursive);
                    }
                    let mut expression = String::from(r"(?s)\A");
                    push_fnmatch(&mut expression, part);
                    expression.push_str(r"\z");
                    compile(&expression).map(Part::Name)
                })
                .collect()
        })
        .collect()
}

fn parts(path: &str) -> impl Iterator<Item = &str> {
    path.split('/').filter(|part| !matches!(*part, "" | "."))
}
fn matches(path: &[&str], pattern: &[Part]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((Part::Recursive, rest)) => {
            matches(path, rest) || !path.is_empty() && matches(&path[1..], pattern)
        },
        Some((Part::Name(name), rest)) => path
            .split_first()
            .is_some_and(|(first, tail)| name.is_match(first) && matches(tail, rest)),
    }
}

fn dependency(base: &str, path: &str) -> Option<String> {
    if path.starts_with('/') {
        return None;
    }
    let mut stack: Vec<_> = parts(base).collect();
    for part in parts(path) {
        if part == ".." {
            stack.pop()?;
        } else {
            stack.push(part)
        }
    }
    Some(if stack.is_empty() {
        ".".into()
    } else {
        stack.join("/")
    })
}

fn members(paths: &[String], tables: &HashMap<String, Value>) -> Result<Value, WriteError> {
    let available: HashMap<_, _> = paths
        .iter()
        .filter(|p| !CONFIG.contains(&p.as_str()))
        .map(|p| (p.rsplit_once('/').map_or(".", |(dir, _)| dir), p))
        .collect();
    if available.contains_key(".") && !tables.contains_key("Cargo.toml") {
        return Ok(json!({"read":["Cargo.toml"]}));
    }
    let root = tables.get("Cargo.toml").unwrap_or(&Value::Null);
    let workspace = &root["workspace"];
    let include = patterns(&workspace["members"])?;
    let exclude = patterns(&workspace["exclude"])?;
    let mut pending = Vec::new();
    for path in paths {
        let dir = path.rsplit_once('/').map_or(".", |(dir, _)| dir);
        let components: Vec<_> = parts(dir).collect();
        if !CONFIG.contains(&path.as_str())
            && (dir == "." || include.iter().any(|pattern| matches(&components, pattern)))
        {
            pending.push(dir.to_owned());
        }
    }
    let mut seen = HashSet::new();
    let mut dirs = Vec::new();
    let mut read = Vec::new();
    while let Some(dir) = pending.pop() {
        let Some(&path) = available.get(dir.as_str()) else {
            continue;
        };
        if !seen.insert(dir.clone()) {
            continue;
        }
        let components: Vec<_> = parts(&dir).collect();
        if exclude
            .iter()
            .any(|pattern| (0..=components.len()).any(|n| matches(&components[..n], pattern)))
        {
            continue;
        }
        let Some(table) = tables.get(path) else {
            read.push(path);
            continue;
        };
        if !table["package"]["name"].is_string() {
            continue;
        }
        let targets = table["target"]
            .as_object()
            .into_iter()
            .flat_map(|map| map.values());
        for owner in std::iter::once(table).chain(targets) {
            for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
                for (name, spec) in owner[key].as_object().into_iter().flatten() {
                    let (base, source) = if spec["workspace"] == true {
                        (".", &workspace["dependencies"][name.as_str()])
                    } else {
                        (dir.as_str(), spec)
                    };
                    if let Some(dep) = source["path"].as_str().and_then(|p| dependency(base, p)) {
                        pending.push(dep)
                    }
                }
            }
        }
        dirs.push(dir);
    }
    if !read.is_empty() {
        return Ok(json!({"read":read}));
    }
    dirs.sort_by_key(|dir| (Reverse(parts(dir).count()), dir.clone()));
    Ok(
        json!({"directories":dirs,"configs":CONFIG.iter().filter(|config|paths.iter().any(|p|p==**config)).collect::<Vec<_>>()}),
    )
}

// The ticket extension compiles without the executable's Git and TOML modules.
fn push_fnmatch(regex: &mut String, pattern: &str) {
    let words: Vec<_> = pattern.chars().collect();
    let mut cursor = 0;
    while let Some(&word) = words.get(cursor) {
        cursor += 1;
        match word {
            '*' if cursor > 1 && words[cursor - 2] == '*' => {},
            '*' => regex.push_str(".*"),
            '?' => regex.push('.'),
            '[' if let Some(end) = class_end(&words, cursor) => {
                write_class(&words[cursor..end], regex);
                cursor = end + 1;
            },
            _ => regex.push_str(&regex::escape(word.encode_utf8(&mut [0; 4]))),
        }
    }
}

fn class_end(chars: &[char], mut cursor: usize) -> Option<usize> {
    if chars.get(cursor) == Some(&'!') {
        cursor += 1;
    }
    if chars.get(cursor) == Some(&']') {
        cursor += 1;
    }
    (cursor..chars.len()).find(|&index| chars[index] == ']')
}

fn write_class(chars: &[char], regex: &mut String) {
    let chunks = class_chunks(chars);
    let mut class = String::new();
    for (index, members) in chunks.iter().enumerate() {
        if index != 0 {
            class.push('-');
        }
        write_class_members(members, &mut class);
    }
    match class.as_str() {
        "" => regex.push_str(r"[^\s\S]"),
        "!" => regex.push('.'),
        _ => {
            regex.push('[');
            if let Some(members) = class.strip_prefix('!') {
                regex.push('^');
                regex.push_str(members);
            } else {
                regex.push_str(&class);
            }
            regex.push(']');
        },
    }
}

fn class_chunks(chars: &[char]) -> Vec<Vec<char>> {
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut next = 1 + usize::from(chars.first() == Some(&'!'));
    while let Some(range) = (next..chars.len()).find(|&index| chars[index] == '-') {
        chunks.push(chars[start..range].to_vec());
        start = range + 1;
        next = range + 3;
    }
    if start < chars.len() {
        chunks.push(chars[start..].to_vec());
    } else if let Some(last) = chunks.last_mut() {
        last.push('-');
    }
    // Python removes reversed ranges from right to left and joins the remaining members.
    for index in (1..chunks.len()).rev() {
        if chunks[index - 1].last() > chunks[index].first() {
            let right = chunks.remove(index);
            let left = &mut chunks[index - 1];
            left.pop();
            left.extend_from_slice(&right[1..]);
        }
    }
    chunks
}

fn write_class_members(members: &[char], regex: &mut String) {
    for &character in members {
        if matches!(character, '\\' | '[' | ']' | '^' | '&' | '~' | '|' | '-') {
            regex.push('\\');
        }
        regex.push(character);
    }
}
