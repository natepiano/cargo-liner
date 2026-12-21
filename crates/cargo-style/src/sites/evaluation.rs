//! Evaluate rule metadata and historical judgments for the ticket reader.

use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::hash_map::Entry;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::catalog;
use super::catalog::Origin;
use super::frontmatter;
use super::frontmatter::Field;
use super::frontmatter::Fields;
use crate::blob_reader::BlobReader;
use crate::outside_reads;
use crate::source_lines;

#[derive(Deserialize)]
#[serde(tag = "evaluation", rename_all = "snake_case")]
pub(crate) enum Evaluation {
    Metadata {
        path: PathBuf,
        text: String,
    },
    Units {
        corpus: Corpus,
        files:  Vec<PathBuf>,
    },
    Focus {
        corpus:    Corpus,
        requested: Vec<String>,
    },
    Pins {
        path:   PathBuf,
        origin: Origin,
        root:   PathBuf,
        store:  (u64, u64),
        blobs:  Vec<String>,
    },
    History {
        path:     PathBuf,
        origin:   Origin,
        blob:     String,
        identity: String,
        judged:   String,
        compared: String,
    },
}

impl Evaluation {
    pub(crate) fn evaluate(&self) -> Value { self.with_readers(&mut HashMap::new()) }

    pub(crate) fn with_readers(
        &self,
        readers: &mut HashMap<(PathBuf, (u64, u64)), BlobReader>,
    ) -> Value {
        match self {
            Self::Pins {
                path,
                origin,
                root,
                store,
                blobs,
            } => {
                let key = (root.clone(), *store);
                let reader = match readers.entry(key) {
                    Entry::Occupied(entry) => entry.into_mut(),
                    Entry::Vacant(entry) => {
                        let Ok(reader) = BlobReader::open(root) else {
                            return json!({"identities":{}});
                        };
                        entry.insert(reader)
                    },
                };
                let identities: HashMap<_, _> = blobs
                    .iter()
                    .map(|blob| {
                        let identity = reader
                            .raw_bytes(blob)
                            .ok()
                            .flatten()
                            .and_then(|bytes| origin.validate_pin(path, &bytes))
                            .unwrap_or_default();
                        (blob, identity)
                    })
                    .collect();
                json!({"identities":identities})
            },
            Self::Metadata { path, text } => {
                let title = title(path, text);
                fields(path, text).map_or_else(
                    |reason| json!({"title": title, "invalid": reason}),
                    |fields| metadata(path, title, &fields),
                )
            },
            Self::Units { corpus, files } => corpus.units(files).unwrap_or_else(invalid),
            Self::Focus { corpus, requested } => corpus.focus(requested).unwrap_or_else(invalid),
            Self::History {
                path,
                origin,
                blob,
                identity,
                judged,
                compared,
            } => {
                let read = |pin: &str| {
                    if pin == blob {
                        identity.clone()
                    } else {
                        origin.historical_identity(path, pin).unwrap_or_default()
                    }
                };
                let previous = read(judged);
                let unchanged =
                    !previous.is_empty() && (judged == compared || previous == read(compared));
                json!({"identity":previous, "unchanged":unchanged})
            },
        }
    }
}

fn invalid(reason: String) -> Value { json!({"invalid":Value::String(reason)}) }

pub(super) fn metadata(path: &Path, title: &str, fields: &Fields) -> Value {
    match prefilter(path, fields) {
        Ok(value) => json!({"title": title, "fields": fields, "pre_filter": value}),
        Err(reason) => json!({"title": title, "fields": fields, "invalid_filter": reason}),
    }
}

pub(super) fn title<'a>(path: &'a Path, text: &'a str) -> &'a str {
    source_lines::split_lines(text)
        .find(|line| line.starts_with('#'))
        .map_or_else(
            || {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default()
            },
            |line| line.trim_start_matches('#').trim(),
        )
}

fn fields(path: &Path, text: &str) -> Result<Fields, String> {
    frontmatter::parse(text).map_err(|reason| frontmatter::diagnostic(path, &reason))
}

fn prefilter<'a>(path: &Path, fields: &'a Fields) -> Result<&'a str, String> {
    match fields.get("pre_filter") {
        Some(Field::Scalar(value)) => Ok(value),
        None => Ok(""),
        _ => Err(format!("{}: pre_filter must be a scalar", path.display())),
    }
}

fn wikilink(value: &str) -> Option<&str> {
    let value = value.trim();
    let value =
        if value.len() >= 2 && value.starts_with(['\'', '"']) && value.ends_with(['\'', '"']) {
            &value[1..value.len() - 1]
        } else {
            value
        };
    value
        .strip_prefix("[[")?
        .strip_suffix("]]")
        .map(str::trim)
        .filter(|stem| !stem.is_empty())
}

#[derive(Deserialize)]
pub(crate) struct Corpus {
    global_root: PathBuf,
    project:     PathBuf,
    paths:       Vec<PathBuf>,
}

impl Corpus {
    fn guideline(&self, path: &Path) -> String {
        if let Ok(relative) = path.strip_prefix(&self.global_root) {
            return relative.display().to_string();
        }
        if let Some((_, tail)) = path.to_string_lossy().split_once("/docs/style/") {
            return format!("docs/style/{tail}");
        }
        path.strip_prefix(&self.project).map_or_else(
            |_| {
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            },
            |relative| relative.display().to_string(),
        )
    }

    fn units(&self, files: &[PathBuf]) -> Result<Value, String> {
        let ids: HashMap<_, _> = self
            .paths
            .iter()
            .filter_map(|path| Some((path.file_stem()?.to_str()?, self.guideline(path))))
            .collect();
        let mut units = Vec::new();
        for (index, path) in files.iter().enumerate() {
            let text = match outside_reads::read_to_string(path) {
                Ok(text) => text,
                Err(error) => return Ok(json!({"error":format!("{}: {error}",path.display())})),
            };
            let fields = fields(path, &text)?;
            let tags = catalog::values(&fields, "tags")?;
            let links = catalog::values(&fields, "see_also")?;
            let mut seen = HashSet::new();
            let related: Vec<_> = links
                .iter()
                .filter_map(|link| ids.get(wikilink(link)?))
                .filter(|id| seen.insert(*id))
                .collect();
            let id = self.guideline(path);
            units.push(json!({"unit_id":id,"budget_cost":usize::from(!tags.iter().any(|tag|tag=="non-negotiable")),
                "checklist_index":index+1,"display_name":title(path,&text),"guideline_ids":[id],
                "see_also_guideline_ids":related,"pre_filter":prefilter(path,&fields)?}));
        }
        Ok(json!({"units":units}))
    }

    fn focus(&self, requested: &[String]) -> Result<Value, String> {
        let mut ids = HashMap::new();
        let mut names = HashMap::new();
        let mut stems = HashMap::new();
        for path in &self.paths {
            let _ = ids.insert(self.guideline(path), path);
            let _ = names.insert(path.file_name().unwrap_or_default().to_string_lossy(), path);
            let _ = stems.insert(path.file_stem().unwrap_or_default().to_string_lossy(), path);
        }
        let mut seen = HashSet::new();
        let mut targets = Vec::new();
        for raw in requested {
            let key = raw.trim();
            if key.is_empty() {
                continue;
            }
            let absolute = key
                .strip_prefix("~/")
                .and_then(|tail| outside_reads::home_dir().map(|home| home.join(tail)))
                .unwrap_or_else(|| PathBuf::from(key));
            let path = ids
                .get(key)
                .or_else(|| names.get(key))
                .or_else(|| stems.get(key))
                .or_else(|| {
                    key.strip_suffix(".md").map_or_else(
                        || names.get(format!("{key}.md").as_str()),
                        |stem| stems.get(stem),
                    )
                })
                .copied()
                .or_else(|| {
                    (absolute.is_absolute() && outside_reads::canonicalize(&absolute).is_ok())
                        .then_some(&absolute)
                })
                .ok_or_else(|| format!("Could not resolve guideline: {raw}"))?;
            if seen.insert(outside_reads::canonicalize(path).unwrap_or_else(|_| path.clone())) {
                targets.push(path.clone());
            }
        }
        Ok(json!({"targets":targets}))
    }
}
