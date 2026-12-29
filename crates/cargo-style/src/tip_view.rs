//! Read the committed files and crate scopes that a judgment covers.

#[path = "tree_inventory/workspace.rs"]
mod workspace;
use std::collections::BTreeMap;
use std::rc::Rc;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Error as JsonError;
use toml::Table;
use toml::Value;
use workspace::FilePattern;
use workspace::Manifest;
pub(crate) use workspace::path_parts;

use crate::constants::IGNORE_FILES;
use crate::facts;
use crate::finding_source::EntryKind;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::finding_source::SourceText;
use crate::finding_source::TreeBlobs;
use crate::finding_source::TreeEntries;
use crate::finding_source::TreeEntry;
use crate::footprint;
use crate::site_ledger::InputScope;
use crate::site_ledger::ReadScope;
use crate::sites;
use crate::tip_reads;

pub(crate) struct RepositoryTip {
    commit:     String,
    entries:    Rc<TreeEntries>,
    crates:     Vec<String>,
    rust_files: BTreeMap<String, String>,
}

pub(crate) enum TipReading {
    Read(RepositoryTip),
    Unreadable,
}

type Inputs<'a> = BTreeMap<&'a str, &'a TreeEntry>;

#[derive(Debug, thiserror::Error)]
#[error("missing required input {path:?}")]
pub(crate) struct MissingInput {
    path: String,
}

impl RepositoryTip {
    pub(crate) fn read(
        source: &mut FindingSource<'_>,
        commit: &str,
    ) -> Result<TipReading, FindingSourceFailure> {
        let TreeBlobs::Listed(entries) = source.tree(commit)? else {
            return Ok(TipReading::Unreadable);
        };
        let entries = Rc::clone(entries);
        let mut manifests = BTreeMap::new();
        for (path, entry) in entries.iter().filter(|(path, entry)| {
            entry.kind == EntryKind::Blob && path.rsplit('/').next() == Some("Cargo.toml")
        }) {
            let text = match source.source(&entry.object)? {
                SourceText::Utf8(source) => source.lines.text().to_owned(),
                SourceText::NotUtf8(text) => text.clone(),
            };
            let _ = manifests.insert(parent(path).to_owned(), text);
        }
        let crates = source
            .workspace_members(commit, &manifests)?
            .into_iter()
            .map(|member| member.directory)
            .collect();
        let ignored = IgnorePaths::read(source, IgnoreEncoding::ReplaceInvalid, |path| {
            entries
                .get(path)
                .filter(|entry| entry.kind == EntryKind::Blob)
                .map(|entry| entry.object.as_str())
        })?;
        let rust_files = entries
            .iter()
            .filter(|(path, entry)| {
                entry.kind == EntryKind::Blob && is_rust_path(path) && !ignored.matches(path)
            })
            .map(|(path, entry)| (path.clone(), entry.object.clone()))
            .collect();
        Ok(TipReading::Read(Self {
            commit: commit.to_owned(),
            entries,
            crates,
            rust_files,
        }))
    }

    pub(crate) fn retained_index_bytes(&self) -> usize {
        self.rust_files
            .iter()
            .map(|(path, object)| {
                size_of::<(String, String)>() + path.capacity() + object.capacity()
            })
            .sum::<usize>()
            + self
                .crates
                .iter()
                .map(|name| size_of::<String>() + name.capacity())
                .sum::<usize>()
    }

    pub(crate) fn entry(&self, path: &str) -> Option<&TreeEntry> {
        tip_reads::path(&self.commit, path);
        self.entries
            .get(path)
            .filter(|entry| entry.kind != EntryKind::Directory)
    }

    pub(crate) fn blob(&self, path: &str) -> Option<&str> {
        tip_reads::path(&self.commit, path);
        self.rust_files.get(path).map(String::as_str).or_else(|| {
            self.entry(path)
                .filter(|entry| entry.kind == EntryKind::Blob)
                .map(|entry| entry.object.as_str())
        })
    }

    pub(crate) fn crates(&self) -> impl Iterator<Item = &str> {
        self.crates.iter().map(String::as_str)
    }

    pub(crate) fn crate_of(&self, path: &str) -> &str {
        self.crates
            .iter()
            .find(|directory| footprint::under(path, directory))
            .map_or(".", String::as_str)
    }

    pub(crate) fn rust_paths(&self) -> impl Iterator<Item = &str> {
        tip_reads::whole(&self.commit);
        self.rust_files.keys().map(String::as_str)
    }

    pub(crate) fn has_rust_path(&self, path: &str) -> bool {
        tip_reads::path(&self.commit, path);
        self.rust_files.contains_key(path)
    }

    pub(crate) fn crate_rust_paths<'a>(
        &'a self,
        crate_name: &'a str,
    ) -> impl Iterator<Item = &'a str> {
        tip_reads::folder(&self.commit, crate_name);
        self.entries
            .iter()
            .filter(move |(path, entry)| {
                entry.kind == EntryKind::Blob
                    && is_rust_path(path)
                    && self.crate_of(path) == crate_name
            })
            .map(|(path, _)| path.as_str())
    }

    pub(crate) fn inputs<'a>(
        &'a self,
        scope: InputScope,
        path: &str,
        reads: &ReadScope,
    ) -> Result<Inputs<'a>, MissingInput> {
        if let ReadScope::Explicit(paths) = reads {
            return std::iter::once(path)
                .chain(paths.iter().map(String::as_str))
                .map(|name| {
                    tip_reads::path(&self.commit, name);
                    self.entries
                        .get_key_value(name)
                        .filter(|(_, entry)| entry.kind == EntryKind::Blob)
                        .map(|(name, entry)| (name.as_str(), entry))
                        .ok_or_else(|| MissingInput {
                            path: name.to_owned(),
                        })
                })
                .collect();
        }
        if matches!(scope, InputScope::Module | InputScope::File) && self.blob(path).is_none() {
            return Err(MissingInput {
                path: path.to_owned(),
            });
        }
        let crate_dir = self.crate_of(path);
        let directory = parent(path);
        let parent_module = format!("{directory}.rs");
        // A workspace manifest change drops every record, so the manifest scope records nothing.
        match scope {
            InputScope::File => tip_reads::path(&self.commit, path),
            InputScope::Module => {
                tip_reads::folder(&self.commit, directory);
                tip_reads::path(&self.commit, &parent_module);
            },
            InputScope::Manifest => {},
            InputScope::Crate => tip_reads::folder(&self.commit, crate_dir),
        }
        Ok(self
            .entries
            .iter()
            .filter(|(name, entry)| {
                entry.kind != EntryKind::Directory
                    && match scope {
                        InputScope::File => *name == path,
                        InputScope::Module => {
                            is_rust_path(name)
                                && (parent(name) == directory || *name == &parent_module)
                        },
                        InputScope::Manifest => {
                            *name == "Cargo.toml"
                                || (name.ends_with("/Cargo.toml")
                                    && self.crates.iter().any(|member| member == parent(name)))
                        },
                        InputScope::Crate if crate_dir == "." => self.crate_of(name) == ".",
                        InputScope::Crate => footprint::under(name, crate_dir),
                    }
            })
            .map(|(name, entry)| (name.as_str(), entry))
            .collect())
    }

    pub(crate) fn fingerprint(
        &self,
        scope: FingerprintSource<'_>,
        inputs: &Inputs<'_>,
    ) -> Result<String, JsonError> {
        match scope {
            FingerprintSource::FileBlob(path) => return Ok(inputs[path].object.clone()),
            FingerprintSource::CrateTree(directory) => {
                tip_reads::folder(&self.commit, directory);
                if directory != "."
                    && let Some(entry) = self.entries.get(directory)
                {
                    return Ok(entry.object.clone());
                }
            },
            FingerprintSource::Entries => {},
        }
        let pairs: Vec<_> = inputs
            .iter()
            .filter(|(_, entry)| entry.kind == EntryKind::Blob)
            .map(|(path, entry)| (*path, entry.object.as_str()))
            .collect();
        facts::python_json_digest(&pairs)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum FingerprintSource<'a> {
    FileBlob(&'a str),
    CrateTree(&'a str),
    Entries,
}

pub(crate) fn is_rust_path(path: &str) -> bool { path.as_bytes().ends_with(b".rs") }

pub(crate) fn is_markdown_path(path: &str) -> bool { path.as_bytes().ends_with(b".md") }

/// Join a repository directory and a name, as Python `PurePosixPath(directory) / name` does.
pub(crate) fn join_repo(directory: &str, name: &str) -> String {
    if matches!(directory, "." | "") {
        name.to_owned()
    } else {
        format!("{directory}/{name}")
    }
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/')
        .map_or(".", |(directory, _)| directory)
}

fn strings(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn ignore_patterns(
    table: &Table,
    patterns: &mut Vec<IgnorePattern>,
) -> Result<(), FindingSourceFailure> {
    for (key, value) in table {
        if matches!(
            key.as_str(),
            "ignore" | "ignored" | "exclude" | "excludes" | "ignored_paths" | "ignore_paths"
        ) {
            for pattern in strings(value) {
                patterns.push(IgnorePattern::new(pattern)?);
            }
        }
        if let Some(nested) = value.as_table() {
            ignore_patterns(nested, patterns)?;
        }
    }
    Ok(())
}

pub(crate) struct IgnorePaths(Vec<IgnorePattern>);

#[derive(Clone, Copy)]
pub(crate) enum IgnoreEncoding {
    ReplaceInvalid,
    Strict,
}

impl IgnorePaths {
    pub(crate) fn read<'a>(
        source: &mut FindingSource<'_>,
        encoding: IgnoreEncoding,
        blob: impl Fn(&str) -> Option<&'a str>,
    ) -> Result<Self, FindingSourceFailure> {
        let mut patterns = Vec::new();
        for path in IGNORE_FILES {
            let Some(blob) = blob(path) else { continue };
            let text = match source.source(blob)? {
                SourceText::Utf8(source) => source.lines.text(),
                SourceText::NotUtf8(text) if matches!(encoding, IgnoreEncoding::ReplaceInvalid) => {
                    text
                },
                SourceText::NotUtf8(_) => {
                    return Err(FindingSourceFailure::IgnoreEncoding(path.to_owned()));
                },
            };
            let table = sites::read_toml_1_0(text).map_err(|source| {
                FindingSourceFailure::IgnoreConfig {
                    path:   path.to_owned(),
                    source: Box::new(source),
                }
            })?;
            ignore_patterns(&table, &mut patterns)?;
        }
        Ok(Self(patterns))
    }

    pub(crate) fn matches(&self, path: &str) -> bool {
        parent(path).split('/').any(|part| part == "vendor")
            || self.0.iter().any(|pattern| pattern.matches(path))
    }
}

struct IgnorePattern {
    prefix:  String,
    matcher: FilePattern,
    root:    RootIgnore,
}

enum RootIgnore {
    UseFullPattern,
    AlsoMatch(FilePattern),
}

impl IgnorePattern {
    fn new(pattern: &str) -> Result<Self, FindingSourceFailure> {
        let compile = |raw| {
            FilePattern::new(raw).map_err(|source| FindingSourceFailure::IgnorePattern {
                pattern: pattern.to_owned(),
                source,
            })
        };
        let root = match pattern.strip_prefix("**/") {
            Some(raw) => RootIgnore::AlsoMatch(compile(raw)?),
            None => RootIgnore::UseFullPattern,
        };
        Ok(Self {
            prefix: pattern.trim_end_matches('/').to_owned(),
            matcher: compile(pattern)?,
            root,
        })
    }

    fn matches(&self, path: &str) -> bool {
        footprint::under(path, &self.prefix)
            || self.matcher.matches(path)
            || matches!(&self.root, RootIgnore::AlsoMatch(pattern) if pattern.matches(path))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct WorkspaceMember {
    pub(crate) directory: String,
    pub(crate) package:   String,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum WorkspaceReadFailure {
    #[error("cannot parse workspace manifest {path:?}")]
    Manifest {
        path:   String,
        source: Box<toml::de::Error>,
    },
    #[error("invalid workspace path pattern {pattern:?}")]
    Pattern {
        pattern: String,
        source:  regex::Error,
    },
}

pub(crate) fn workspace_members(
    manifests: &BTreeMap<String, String>,
) -> Result<Vec<WorkspaceMember>, WorkspaceReadFailure> {
    let root = read_workspace_manifest(".", manifests.get(".").map_or("", String::as_str))?;
    workspace::members(
        &root,
        manifests.keys().map(String::as_str),
        |directory| read_workspace_manifest(directory, &manifests[directory]),
        |pattern, source| WorkspaceReadFailure::Pattern { pattern, source },
    )
    .map(|members| {
        members
            .into_iter()
            .map(|(directory, package)| WorkspaceMember { directory, package })
            .collect()
    })
}

impl Manifest for Table {
    fn child(&self, key: &str) -> Option<&Self> { self.get(key).and_then(Value::as_table) }
    fn text(&self, key: &str) -> Option<&str> { self.get(key).and_then(Value::as_str) }
    fn inherited(&self) -> bool { self.get("workspace").and_then(Value::as_bool) == Some(true) }
    fn tables(&self) -> impl Iterator<Item = (&str, &Self)> {
        self.iter()
            .filter_map(|(name, value)| value.as_table().map(|table| (name.as_str(), table)))
    }
    fn patterns(&self, key: &str) -> impl Iterator<Item = &str> {
        self.get(key).into_iter().flat_map(strings)
    }
}

fn read_workspace_manifest(directory: &str, text: &str) -> Result<Table, WorkspaceReadFailure> {
    sites::read_toml_1_0(text).map_err(|source| WorkspaceReadFailure::Manifest {
        path:   if directory == "." {
            "Cargo.toml".to_owned()
        } else {
            format!("{directory}/Cargo.toml")
        },
        source: Box::new(source),
    })
}

#[derive(Clone, Copy)]
pub(crate) enum GlobWildcards {
    PathComponent,
}
pub(crate) fn push_fnmatch(regex: &mut String, pattern: &str, wildcards: GlobWildcards) {
    match wildcards {
        GlobWildcards::PathComponent => workspace::append_pattern(regex, pattern, "[^/]*", "[^/]"),
    }
}
