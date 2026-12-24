//! Resolve path attributes for all possible inline module folders.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Error;
use regex::Regex;

use super::PlainPath;
use crate::module_sites;
use crate::rename_classifiers;
use crate::tip_view;
use crate::tokenizer;
use crate::tokenizer::TokenKind;
use crate::word_syntax;

#[derive(Default)]
pub(crate) struct CrossingMounts {
    pub(crate) reasons: Vec<String>,
    pub(crate) mounted: BTreeMap<String, Vec<String>>,
}

enum Mount {
    File(BTreeSet<String>),
    Folder(BTreeSet<String>),
    Unread(&'static str),
}

fn covers(reading: &str, path: &str) -> bool {
    path == reading
        || path
            .strip_prefix(reading)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

impl CrossingMounts {
    pub(crate) fn scan<'a>(
        &mut self,
        path: &str,
        content: &[u8],
        paths: &BTreeSet<&str>,
        shared: &BTreeSet<&str>,
        crate_of: impl Fn(&str) -> &'a str,
        rust_files: &[&str],
    ) {
        for mount in path_attributes(path, content) {
            let home = crate_of(path);
            let (kind, readings) = match mount {
                Mount::Unread(reason) => {
                    self.reasons.push(format!("{path} {reason}"));
                    continue;
                },
                Mount::File(files) => {
                    self.reasons.extend(
                        files
                            .iter()
                            .filter(|file| !tip_view::is_rust_path(file))
                            .map(|file| format!("{path} mounts {file}, which is not a .rs file")),
                    );
                    ("file", files)
                },
                Mount::Folder(folders) => ("folder", folders),
            };
            for reading in readings {
                let outside = reading.starts_with("..");
                if !outside && crate_of(&reading) == home {
                    continue;
                }
                if paths.contains(path)
                    || paths.iter().any(|found| covers(&reading, found))
                    || outside && shared.contains(home)
                {
                    self.reasons
                        .push(format!("{path} mounts {reading}, a {kind} outside {home}"));
                } else if shared.contains(home) {
                    self.mounted.entry(home.to_owned()).or_default().extend(
                        rust_files
                            .iter()
                            .copied()
                            .filter(|file| covers(&reading, file))
                            .map(str::to_owned),
                    );
                }
            }
        }
    }
}

static PATH_TEXT: LazyLock<Result<Regex, Error>> =
    LazyLock::new(|| Regex::new(r"\bpath[\s\x1c-\x1f]*(?:=|/[/*])"));

fn path_attributes(path: &str, content: &[u8]) -> Vec<Mount> {
    let text = String::from_utf8_lossy(content);
    if PATH_TEXT
        .as_ref()
        .is_ok_and(|pattern| !pattern.is_match(&text))
    {
        return Vec::new();
    }
    if matches!(text, std::borrow::Cow::Owned(_)) {
        return vec![Mount::Unread("is not UTF-8")];
    }
    let tokens = tokenizer::tokenize(&text.chars().collect::<Vec<_>>());
    if tokens.iter().any(|token| token.kind == TokenKind::Unknown) {
        return vec![Mount::Unread("does not tokenize")];
    }
    let words = word_syntax::plain_words(&tokens);
    let ends = word_syntax::delimiter_ends(&words);
    let macros = word_syntax::macro_spans(&words, &ends);
    let owners = word_syntax::attribute_owners(&words);
    let mut folders: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut result = Vec::new();
    for (begin, end) in word_syntax::attribute_spans(&words) {
        let start = begin
            + if word_syntax::word(&words, begin + 1) == "!" {
                3
            } else {
                2
            };
        let block = owners
            .get(&begin)
            .filter(|&&owner| words[owner] == "mod" && word_syntax::word(&words, owner + 2) == "{")
            .map(|owner| owner + 2);
        for (index, stop) in path_metas(&words, &ends, start, end - 1) {
            if macros
                .iter()
                .any(|&(open, close)| open < index && index < close)
            {
                result.push(Mount::Unread("holds a path attribute in a macro"));
                continue;
            }
            let literal = super::path_literal(word_syntax::word(&words, index + 2));
            if let PlainPath::Literal(relative) = literal
                && stop == index + 3
                && words[index + 1] == "="
                && !relative.starts_with('/')
            {
                let readings = module_readings(path, &words, &ends, &folders, index, &relative);
                if let Some(open) = block {
                    folders.entry(open).or_default().push(relative);
                    result.push(Mount::Folder(readings));
                } else {
                    result.push(Mount::File(readings));
                }
            } else {
                result.push(Mount::Unread(
                    "holds a path attribute that is not a relative string",
                ));
            }
        }
    }
    result
}

// Only the arguments after a cfg_attr predicate can contain attributes.
fn path_metas(
    words: &[String],
    ends: &BTreeMap<usize, usize>,
    start: usize,
    stop: usize,
) -> Vec<(usize, usize)> {
    let mut pending = vec![(start, stop)];
    let mut result = Vec::new();
    while let Some((index, end)) = pending.pop() {
        let next = word_syntax::word(words, index + 1);
        match word_syntax::word(words, index) {
            "path" if next != "::" => result.push((index, end)),
            "cfg_attr" if next == "(" => {
                let finish = ends.get(&(index + 1)).copied().unwrap_or(end);
                let mut cursor = index + 2;
                let mut part = finish;
                let base = pending.len();
                while cursor < finish {
                    match words[cursor].as_str() {
                        "(" | "[" | "{" => cursor = ends.get(&cursor).copied().unwrap_or(finish),
                        "," => {
                            if part < cursor {
                                pending.push((part, cursor));
                            }
                            part = cursor + 1;
                        },
                        _ => {},
                    }
                    cursor += 1;
                }
                if part < finish {
                    pending.push((part, finish));
                }
                pending[base..].reverse();
            },
            _ => {},
        }
    }
    result
}

fn module_readings(
    path: &str,
    words: &[String],
    ends: &BTreeMap<usize, usize>,
    folders: &BTreeMap<usize, Vec<String>>,
    index: usize,
    relative: &str,
) -> BTreeSet<String> {
    let mut bases = BTreeSet::from([String::new()]);
    let stem = rename_classifiers::stem(path);
    let mut first = true;
    for (start, window) in words[..index].windows(3).enumerate() {
        let block = start + 2;
        if window[0] != "mod"
            || window[2] != "{"
            || ends.get(&block).is_some_and(|&close| close <= index)
        {
            continue;
        }
        let mut children = BTreeSet::new();
        for base in &bases {
            children.insert(tip_view::join_repo(base, &window[1]));
            if first && !matches!(stem, "mod" | "lib" | "main") {
                children.insert(tip_view::join_repo(stem, &window[1]));
            }
            if let Some(names) = folders.get(&block) {
                children.extend(names.iter().map(|name| tip_view::join_repo(base, name)));
            }
        }
        first = false;
        bases = children;
    }
    bases.insert(String::new());
    bases
        .into_iter()
        .map(|base| module_sites::joined_path(path, &tip_view::join_repo(&base, relative)))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::CrossingMounts;

    const LIB: &str = "alpha/src/lib.rs";

    fn read(content: &[u8]) -> CrossingMounts {
        let mut mounts = CrossingMounts::default();
        mounts.scan(
            LIB,
            content,
            &BTreeSet::from(["beta/src/producer.rs"]),
            &BTreeSet::from(["alpha"]),
            |path| {
                if path.starts_with("alpha/") {
                    "alpha"
                } else {
                    "beta"
                }
            },
            &["beta/src/producer.rs", "beta/src/helper.rs"],
        );
        mounts
    }

    #[test]
    fn conditional_and_inline_modules_keep_all_folders() {
        for source in [
            r#"#[path = "../../beta/src/producer.rs"] mod producer;"#,
            r#"#[cfg_attr(all(), cfg_attr(test, path = "../../beta/src/producer.rs"))] mod producer;"#,
            r#"#[path = "a/b"] mod up { #[path = "../../../../beta/src/producer.rs"] mod producer; }"#,
            r#"#[cfg_attr(any(),path=".")] pub mod deep { #[path="../../../beta/src/producer.rs"] pub mod producer; }"#,
        ] {
            let mounts = read(source.as_bytes());
            assert!(
                mounts.reasons.contains(&format!(
                    "{LIB} mounts beta/src/producer.rs, a file outside alpha"
                )),
                "{source}: {:?}",
                mounts.reasons
            );
        }
        let folder = read(br#"#[path = "../../beta/src"] mod mounted { mod producer; }"#);
        assert_eq!(
            folder.reasons,
            [format!("{LIB} mounts beta/src, a folder outside alpha")]
        );
        let helper = read(br#"#[path="../../beta/src/helper.rs"] mod helper;"#);
        assert_eq!(helper.mounted["alpha"], ["beta/src/helper.rs"]);
        let predicate = read(br#"#[cfg_attr(path="test", allow(dead_code))] mod helper;"#);
        assert_eq!(predicate.reasons, Vec::<String>::new());
    }

    #[test]
    fn only_a_path_attribute_mounts_a_file() {
        for source in [
            r#"#[cfg(path = "../../beta/src/helper.rs")] mod helper;"#,
            r#"#[custom(path = "../../beta/src/helper.rs")] mod helper;"#,
            r#"#[path::metadata(path = "../../beta/src/helper.rs")] mod helper;"#,
        ] {
            let mounts = read(source.as_bytes());
            assert_eq!(mounts.reasons, Vec::<String>::new(), "{source}");
            assert!(mounts.mounted.is_empty(), "{source}: {:?}", mounts.mounted);
        }
        let raw = read(br#"#[r#path = "../../beta/src/helper.rs"] mod helper;"#);
        assert_eq!(raw.mounted["alpha"], ["beta/src/helper.rs"]);
    }

    #[test]
    fn unread_and_external_attributes_explain_each_refusal() {
        for (content, reason) in [
            (b"#[path=\xff]".as_slice(), "is not UTF-8"),
            (br#"#[path="file.rs"] mod file; \ "#, "does not tokenize"),
            (
                br#"macro_rules! mount { () => { #[path="x.rs"] mod x; } }"#,
                "holds a path attribute in a macro",
            ),
            (br#"#![path="x.rs"]"#, "holds a path attribute in a macro"),
            (
                br#"#[path=concat!("file",".rs")] mod x;"#,
                "holds a path attribute that is not a relative string",
            ),
            (
                br#"#[path="/file.rs"] mod x;"#,
                "holds a path attribute that is not a relative string",
            ),
            (
                br#"#[path="mount.inc"] mod x;"#,
                "mounts alpha/src/mount.inc, which is not a .rs file",
            ),
            (
                br#"#[path="../../../outside.rs"] mod x;"#,
                "mounts ../outside.rs, a file outside alpha",
            ),
        ] {
            assert_eq!(read(content).reasons, [format!("{LIB} {reason}")]);
        }
    }
}
