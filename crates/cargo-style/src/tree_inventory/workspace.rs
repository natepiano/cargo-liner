//! Match paths and resolve workspace members without a Git reader.
use std::cmp::Reverse;
use std::collections::HashSet;
use std::path::Path;

use regex::Regex;

pub(super) trait Manifest: Sized {
    fn child(&self, key: &str) -> Option<&Self>;
    fn text(&self, key: &str) -> Option<&str>;
    fn inherited(&self) -> bool;
    fn tables(&self) -> impl Iterator<Item = (&str, &Self)>;
    fn patterns(&self, key: &str) -> impl Iterator<Item = &str>;
}

pub(super) fn members<'a, M: Manifest, E>(
    root: &M,
    directories: impl Iterator<Item = &'a str>,
    mut read: impl FnMut(&str) -> Result<M, E>,
    pattern_error: impl Fn(String, regex::Error) -> E,
) -> Result<Vec<(String, String)>, E> {
    let workspace = root.child("workspace");
    let patterns = |key: &str| {
        workspace
            .into_iter()
            .flat_map(|w| w.patterns(key))
            .filter(|pattern| !pattern.starts_with('/'))
            .map(|pattern| {
                WorkspacePattern::new(pattern)
                    .map_err(|error| pattern_error(pattern.to_owned(), error))
            })
            .collect::<Result<Vec<_>, _>>()
    };
    let include = patterns("members")?;
    let exclude = patterns("exclude")?;
    let inherited = workspace.and_then(|w| w.child("dependencies"));
    let mut available = HashSet::new();
    let mut pending = Vec::new();
    for dir in directories {
        available.insert(dir);
        if dir == "." || include.iter().any(|pattern| pattern.matches(dir)) {
            pending.push(dir.to_owned());
        }
    }
    let mut visited = HashSet::new();
    let mut members = Vec::new();
    while let Some(directory) = pending.pop() {
        if !visited.insert(directory.clone())
            || ancestors(&directory).any(|path| exclude.iter().any(|pattern| pattern.matches(path)))
        {
            continue;
        }
        let parsed;
        let manifest = if directory == "." {
            root
        } else {
            parsed = read(&directory)?;
            &parsed
        };
        let Some(package) = manifest.child("package").and_then(|p| p.text("name")) else {
            continue;
        };
        let targets = manifest
            .child("target")
            .into_iter()
            .flat_map(Manifest::tables)
            .map(|(_, table)| table);
        for owner in std::iter::once(manifest).chain(targets) {
            for kind in ["dependencies", "dev-dependencies", "build-dependencies"] {
                for (name, spec) in owner.child(kind).into_iter().flat_map(Manifest::tables) {
                    let (base, dependency) = if spec.inherited() {
                        (".", inherited.and_then(|table| table.child(name)))
                    } else {
                        (directory.as_str(), Some(spec))
                    };
                    if let Some(path) = dependency.and_then(|d| d.text("path"))
                        && !path.starts_with('/')
                        && let Some(path) = normalized_dependency(base, path)
                        && available.contains(path.as_str())
                    {
                        pending.push(path);
                    }
                }
            }
        }
        members.push((directory, package.to_owned()));
    }
    members.sort_by(|left, right| {
        Reverse(path_parts(&left.0).count())
            .cmp(&Reverse(path_parts(&right.0).count()))
            .then_with(|| left.0.cmp(&right.0))
    });
    Ok(members)
}

fn normalized_dependency(base: &str, path: &str) -> Option<String> {
    let mut parts = Vec::new();
    for part in path_parts(base).chain(path_parts(path)) {
        if part == ".." {
            parts.pop()?;
        } else {
            parts.push(part);
        }
    }
    Some(if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
    })
}

fn ancestors(path: &str) -> impl Iterator<Item = &str> {
    Path::new(path)
        .ancestors()
        .map(|path| path.to_str().filter(|path| !path.is_empty()).unwrap_or("."))
}

/// The parts of a `/` path, without empty and `.` parts.
pub(crate) fn path_parts(path: &str) -> impl Iterator<Item = &str> {
    path.split('/').filter(|part| !matches!(*part, "" | "."))
}

struct WorkspacePattern(Vec<WorkspacePart>);

enum WorkspacePart {
    AnyDepth,
    Component(FilePattern),
}

impl WorkspacePattern {
    fn new(pattern: &str) -> Result<Self, regex::Error> {
        path_parts(pattern)
            .map(|part| match part {
                "**" => Ok(WorkspacePart::AnyDepth),
                part => FilePattern::new(part).map(WorkspacePart::Component),
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }

    fn matches(&self, directory: &str) -> bool {
        fn matches(parts: &[&str], patterns: &[WorkspacePart]) -> bool {
            match (parts, patterns) {
                (_, []) => parts.is_empty(),
                (_, [WorkspacePart::AnyDepth, rest @ ..]) => {
                    matches(parts, rest)
                        || parts
                            .split_first()
                            .is_some_and(|(_, tail)| matches(tail, patterns))
                },
                ([part, tail @ ..], [WorkspacePart::Component(pattern), rest @ ..]) => {
                    pattern.matches(part) && matches(tail, rest)
                },
                _ => false,
            }
        }
        matches(&path_parts(directory).collect::<Vec<_>>(), &self.0)
    }
}

pub(super) enum FilePattern {
    Literal(String),
    Glob(Regex),
}

impl FilePattern {
    pub(super) fn new(pattern: &str) -> Result<Self, regex::Error> {
        if !pattern.contains(['*', '?', '[']) {
            return Ok(Self::Literal(pattern.to_owned()));
        }
        let mut regex = String::from("(?s)\\A");
        append_pattern(&mut regex, pattern, ".*", ".");
        regex.push_str("\\z");
        Regex::new(&regex).map(Self::Glob)
    }

    pub(super) fn matches(&self, name: &str) -> bool {
        match self {
            Self::Literal(literal) => name == literal,
            Self::Glob(glob) => glob.is_match(name),
        }
    }
}

pub(super) fn append_pattern(regex: &mut String, pattern: &str, star: &str, question: &str) {
    let words: Vec<_> = pattern.chars().collect();
    let mut cursor = 0;
    while let Some(&word) = words.get(cursor) {
        cursor += 1;
        match word {
            '*' if cursor > 1 && words[cursor - 2] == '*' => {},
            '*' => regex.push_str(star),
            '?' => regex.push_str(question),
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
