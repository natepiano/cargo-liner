//! Plan rule edits. The caller publishes each file atomically.
use std::collections::BTreeMap;
use std::path::Path;

use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use crate::outside_reads;
use crate::outside_reads::Links;
use crate::outside_reads::PathKind;

fn exists(path: &Path) -> bool { outside_reads::path_kind(path, Links::Follow) != PathKind::Absent }

#[derive(Deserialize)]
pub(super) struct RuleChange {
    directory: String,
    name:      String,
    change:    Change,
    markdown:  BTreeMap<String, String>,
    history:   BTreeMap<String, Vec<Vec<String>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Change {
    Rename(String),
    Delete,
}

fn suffix(name: &str) -> String {
    if name.ends_with(".md") {
        name.to_owned()
    } else {
        format!("{name}.md")
    }
}

fn stem(name: &str) -> &str {
    Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
}

impl RuleChange {
    fn history_edits(&self, old: &str) -> BTreeMap<&str, Value> {
        let mut history = BTreeMap::new();
        let id = format!("rust/{old}");
        for (path, runs) in &self.history {
            let mut dropped = Vec::new();
            let mut hits = Vec::new();
            for (run, units) in runs.iter().enumerate() {
                if matches!(self.change, Change::Delete) && units.iter().all(|key| key == &id) {
                    dropped.push(run);
                }
                for (unit, key) in units.iter().enumerate() {
                    if *key == id {
                        hits.push((run, unit));
                    }
                }
            }
            if !hits.is_empty() {
                history.insert(path.as_str(), json!({"units":hits,"runs":dropped}));
            }
        }
        history
    }
    pub(super) fn plan(&self) -> Value {
        let directory = Path::new(&self.directory);
        let old = if exists(&directory.join(&self.name)) {
            self.name.clone()
        } else {
            suffix(&self.name)
        };
        let source = directory.join(&old);
        let mut links = BTreeMap::new();
        let mut front = BTreeMap::new();
        let mut references = 0;
        let history = self.history_edits(&old);
        let action = match &self.change {
            Change::Rename(name) => {
                let new = suffix(name);
                let target = directory.join(&new);
                if exists(&source) && exists(&target) {
                    return json!({"refusal":format!("Target style file already exists: {new}")});
                }
                if !exists(&source) && !outside_reads::is_file(&target) {
                    return json!({"refusal":format!("Source style file not found: {old}")});
                }
                let from = stem(&old);
                let to = stem(&new);
                for (path, text) in &self.markdown {
                    let output = if Path::new(path) == source {
                        target.as_path()
                    } else {
                        Path::new(path)
                    };
                    let updated = text
                        .replace(&format!("[[{from}]]"), &format!("[[{to}]]"))
                        .replace(&format!("[[{from}|"), &format!("[[{to}|"));
                    if updated != *text {
                        links.insert(output.to_owned(), updated);
                    }
                }
                json!({"new":new,"move":exists(&source),"replacement":format!("rust/{new}")})
            },
            Change::Delete => {
                let name = stem(&old);
                let escaped = regex::escape(name);
                let Ok(alias) = Regex::new(&format!(r"\[\[{escaped}\|([^\]]+)\]\]")) else {
                    return json!({"error":"invalid link pattern"});
                };
                let Ok(entry) = Regex::new(&format!(
                    r#"^(see_also:|\s*-)\s*"?\[\[{escaped}(\|[^\]]+)?\]\]"?\s*$"#
                )) else {
                    return json!({"error":"invalid entry pattern"});
                };
                for (path, text) in &self.markdown {
                    let (clean, count) = strip_entries(text, &entry);
                    if count > 0 {
                        references += count;
                        front.insert(path, clean.clone());
                    }
                    let path = Path::new(path);
                    if path != source {
                        let updated = alias
                            .replace_all(&clean, "$1")
                            .replace(&format!("[[{name}]]"), name);
                        if updated != clean {
                            links.insert(path.to_owned(), updated);
                        }
                    }
                }
                json!({"delete":true})
            },
        };
        json!({"old":old,"action":action,"links":links,"front":front,"references":references,"history":history})
    }
}

fn strip_entries(text: &str, entry: &Regex) -> (String, usize) {
    let mut parts = text.splitn(3, "---\n");
    let (Some(""), Some(header), Some(body)) = (parts.next(), parts.next(), parts.next()) else {
        return (text.to_owned(), 0);
    };
    let mut kept = Vec::new();
    let mut list = false;
    let mut count = 0;
    for line in header.lines() {
        if line.starts_with("see_also:")
            || line.split_once(':').is_some_and(|(key, _)| {
                !key.is_empty() && key.bytes().all(|c| c.is_ascii_lowercase() || c == b'_')
            })
        {
            list = line.trim_end() == "see_also:";
        }
        if (list || line.starts_with("see_also:")) && entry.is_match(line) {
            count += 1;
        } else {
            kept.push(line);
        }
    }
    if count == 0 {
        return (text.to_owned(), 0);
    }
    let mut header = kept.join("\n");
    if !header.ends_with('\n') {
        header.push('\n');
    }
    (format!("---\n{header}---\n{body}"), count)
}
