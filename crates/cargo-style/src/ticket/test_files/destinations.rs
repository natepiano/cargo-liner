//! Follow external module declarations from each crate root at one commit.

use std::collections::HashMap;
use std::collections::HashSet;
use std::error::Error;
use std::rc::Rc;

use crate::enclosing_items;
use crate::enclosing_items::UnreadableItems;
use crate::finding_source::EntryKind;
use crate::finding_source::FindingSource;
use crate::finding_source::SourceText;
use crate::finding_source::TreeBlobs;
use crate::finding_source::TreeEntries;
use crate::source_lines::SourceLines;
use crate::tokenizer;
use crate::word_syntax;

pub(super) struct Destination {
    pub(super) path:   String,
    pub(super) module: String,
}

#[derive(Default)]
struct Modules {
    readable: bool,
    children: HashMap<String, bool>,
    tests:    Vec<(String, String)>,
}

#[derive(PartialEq, Eq)]
enum ModuleLocation {
    Root,
    Child,
    FileOnly,
}

fn has_file(entries: &TreeEntries, path: &str) -> bool {
    entries
        .get(path)
        .is_some_and(|entry| entry.kind != EntryKind::Directory)
}

fn crate_roots(entries: &TreeEntries) -> HashSet<&str> {
    let mut roots = HashSet::new();
    for path in entries.keys().filter(|path| has_file(entries, path)) {
        let Some((folder, name)) = path.rsplit_once('/') else {
            continue;
        };
        if matches!(name, "lib.rs" | "main.rs" | "mod.rs")
            && (folder == "src"
                || folder
                    .strip_suffix("/src")
                    .is_some_and(|parent| has_file(entries, &format!("{parent}/Cargo.toml"))))
            && !has_file(entries, &format!("{folder}/Cargo.toml"))
        {
            roots.insert(folder);
        }
    }
    roots
}

pub(super) fn read(
    source: &mut FindingSource<'_>,
    commit: &str,
) -> Result<HashMap<String, Destination>, Box<dyn Error>> {
    let TreeBlobs::Listed(entries) = source.tree(commit)? else {
        return Err(format!("cannot read test file tree {commit}").into());
    };
    let entries = Rc::clone(entries);
    let file = |path: &str| has_file(&entries, path);
    let mut pending = Vec::new();
    for folder in crate_roots(&entries) {
        let root = if file(&format!("{folder}/lib.rs")) {
            "lib"
        } else {
            "main"
        };
        pending.push((
            folder.to_owned(),
            vec![format!("{folder}/{root}.rs"), format!("{folder}/mod.rs")],
            ModuleLocation::Root,
        ));
    }
    let mut choices = HashMap::new();
    'module: while let Some((base, paths, location)) = pending.pop() {
        let root = location == ModuleLocation::Root;
        // Python checks every file of the same module before it follows a child.
        let mut children = HashMap::new();
        let mut tests = Vec::new();
        let mut readable = true;
        for path in paths {
            if !file(&path) {
                continue;
            }
            let lines = match source.source(&entries[&path].object) {
                Ok(SourceText::Utf8(parent)) => Rc::clone(&parent.lines),
                Ok(SourceText::NotUtf8(text)) => Rc::new(SourceLines::from(text.clone())),
                Err(_) => continue 'module,
            };
            let Some(modules) = scan_source(&lines, root) else {
                continue 'module;
            };
            readable &= modules.readable;
            for (name, safe) in modules.children {
                children
                    .entry(name)
                    .and_modify(|allowed| *allowed &= safe)
                    .or_insert(safe);
            }
            for (module, literal) in modules.tests {
                let Some(test) = test_file(&path, &base, &module, &literal) else {
                    continue;
                };
                if test.ends_with("_tests.rs") && file(&test) {
                    tests.push((
                        test,
                        Destination {
                            path: path.clone(),
                            module,
                        },
                    ));
                }
            }
        }
        for (test, destination) in tests {
            choices
                .entry(test)
                .and_modify(|choice| *choice = None)
                .or_insert(Some(destination));
        }
        if !readable || location == ModuleLocation::FileOnly {
            continue;
        }
        for (child, safe) in children {
            if !safe {
                continue;
            }
            let folder = format!("{base}/{child}");
            let mut paths = Vec::new();
            if !(root && matches!(child.as_str(), "lib" | "main")) {
                paths.push(format!("{folder}.rs"));
            }
            let location = if root && child == "bin" || file(&format!("{folder}/Cargo.toml")) {
                ModuleLocation::FileOnly
            } else {
                paths.push(format!("{folder}/mod.rs"));
                ModuleLocation::Child
            };
            if paths.iter().any(|path| file(path)) {
                pending.push((folder, paths, location));
            }
        }
    }
    Ok(choices
        .into_iter()
        .filter_map(|(path, choice)| choice.map(|value| (path, value)))
        .collect())
}

fn test_file(path: &str, base: &str, module: &str, literal: &str) -> Option<String> {
    let (folder, name) = path.rsplit_once('/')?;
    if !literal.is_empty() {
        return Some(format!("{folder}/{literal}"));
    }
    let directory = match name {
        "lib.rs" | "main.rs" | "mod.rs" => folder,
        _ => base,
    };
    Some(format!("{directory}/{module}.rs"))
}

#[cfg(test)]
fn scan(text: &str, root: bool) -> Option<Modules> {
    scan_source(&SourceLines::from(text.to_owned()), root)
}

fn scan_source(source: &SourceLines, root: bool) -> Option<Modules> {
    let reading = tokenizer::read_with_comments(&source.text().chars().collect::<Vec<_>>());
    let words: Vec<_> = reading
        .tokens
        .iter()
        .map(|token| token.value.clone())
        .collect();
    if !root
        && word_syntax::attribute_spans(&words)
            .into_iter()
            .any(|(begin, end)| {
                words[begin + 1] == "!"
                    && (end < begin + 4 || !attribute(&words[begin + 3..end - 1], true))
            })
    {
        return None;
    }
    let mut modules = Modules::default();
    let items = match enclosing_items::read(source, &reading.tokens) {
        Ok(items) => items,
        Err(UnreadableItems::Tokens) => return None,
        Err(UnreadableItems::Items) => return Some(modules),
    };
    modules.readable = true;
    for item in items {
        if item.identity.len() != 1 || item.kind != "mod" || words[item.tokens.end - 1] != ";" {
            continue;
        }
        let keyword = item.tokens.end.checked_sub(3)?;
        if keyword < item.tokens.start || words[keyword] != "mod" {
            continue;
        }
        let name = &words[keyword + 1];
        let prefix = &words[item.tokens.start..keyword];
        let safe = word_syntax::attribute_spans(prefix)
            .into_iter()
            .all(|(begin, end)| {
                attribute(&prefix[begin + 2..end - 1], false)
                    && !reading.comments.iter().any(|comment| {
                        item.tokens.start + begin < comment.token_position
                            && comment.token_position < item.tokens.start + end
                    })
            });
        modules
            .children
            .entry(name.clone())
            .and_modify(|allowed| *allowed &= safe)
            .or_insert(safe);
        if let Some(literal) = test_path(prefix) {
            modules.tests.push((name.clone(), literal));
        }
    }
    Some(modules)
}

fn attribute(words: &[String], inner: bool) -> bool {
    let second = word_syntax::word(words, 1);
    if second == "::" || word_syntax::identifier(second) {
        return false;
    }
    match word_syntax::word(words, 0) {
        "derive" if second == "(" && words.last().is_some_and(|word| word == ")") => words
            [2..words.len() - 1]
            .split(|word| word == ",")
            .all(standard_derive),
        "cfg" | "allow" | "deny" | "warn" | "forbid" | "doc" | "expect" => true,
        "must_use" | "inline" | "cold" | "repr" | "non_exhaustive" | "default" => !inner,
        "cfg_attr"
            if word_syntax::word(words, 1) == "("
                && word_syntax::closing(words, 1) == words.len() - 1 =>
        {
            let mut cursor = 2;
            let mut begin = 2;
            let mut predicate = true;
            while cursor < words.len() {
                match words[cursor].as_str() {
                    "(" | "[" | "{" => cursor = word_syntax::closing(words, cursor),
                    "," | ")" => {
                        if !predicate && begin < cursor && !attribute(&words[begin..cursor], inner)
                        {
                            return false;
                        }
                        predicate = false;
                        begin = cursor + 1;
                    },
                    _ => {},
                }
                cursor += 1;
            }
            true
        },
        _ => false,
    }
}

fn standard_derive(words: &[String]) -> bool {
    let Some((name, prefix)) = words.split_last() else {
        return true;
    };
    matches!(
        name.as_str(),
        "Debug" | "Clone" | "Copy" | "PartialEq" | "Eq" | "PartialOrd" | "Ord" | "Hash" | "Default"
    ) && (prefix.is_empty()
        || prefix == ["std", "::"]
        || prefix == ["core", "::"]
        || prefix == ["::", "std", "::"]
        || prefix == ["::", "core", "::"])
}

fn test_path(words: &[String]) -> Option<String> {
    let mut test = false;
    let mut literal = None;
    let mut cursor = 0;
    for (begin, end) in word_syntax::attribute_spans(words) {
        if begin != cursor {
            return None;
        }
        let part = &words[begin..end];
        if !test && part == ["#", "[", "cfg", "(", "test", ")", "]"] {
            test = true;
        } else if literal.is_none()
            && part.len() == 6
            && part[..4] == ["#", "[", "path", "="]
            && part[5] == "]"
        {
            let path = part[4].strip_prefix('"')?.strip_suffix('"')?;
            if path.is_empty() || path.contains(['/', '\\', '"']) {
                return None;
            }
            literal = Some(path.to_owned());
        } else {
            return None;
        }
        cursor = end;
    }
    (test && cursor == words.len()).then(|| literal.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::scan;

    #[test]
    fn test_files_exclude_other_declarations() {
        for declaration in [
            "mod widget_tests;",
            "#[cfg(test)] pub mod widget_tests;",
            r#"#[cfg(test)] #[path="../widget_tests.rs"] mod tests;"#,
            r#"#[cfg(test)] #[path=r"widget_tests.rs"] mod tests;"#,
            "#[cfg(test)] #[path=17] mod tests;",
            r#"#[cfg(test)] #[path="widget_tests.rs"] #[path="other.rs"] mod tests;"#,
            "#[cfg(test)] #[allow(dead_code)] mod widget_tests;",
            r#"#[cfg_attr(all(),path="widget_tests.rs")] mod tests;"#,
            "mod nested { #[cfg(test)] mod widget_tests; }",
        ] {
            assert!(
                scan(declaration, true).is_some_and(|modules| modules.tests.is_empty()),
                "{declaration}"
            );
        }
    }

    #[test]
    fn test_files_reject_conditional_paths_and_macros() {
        for attribute in [
            r#"#[cfg_attr(test,path="owner.rs")]"#,
            r#"#[cfg_attr(test,cfg_attr(all(),path="owner.rs"))]"#,
            "#[cfg_attr(test,custom_macro)]",
            "#[cfg(/* comment */ test)]",
        ] {
            let text = format!("{attribute} pub(crate) mod owner;");
            assert!(
                scan(&text, true)
                    .is_some_and(|modules| modules.children.get("owner") == Some(&false)),
                "{attribute}"
            );
        }
    }
}
