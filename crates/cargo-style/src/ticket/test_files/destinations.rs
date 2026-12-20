//! Follow external module declarations from each crate root at one commit.

use std::collections::HashMap;
use std::collections::HashSet;
use std::error::Error;
use std::rc::Rc;

use crate::enclosing_items;
use crate::finding_source::FindingSource;
use crate::finding_source::SourceText;
use crate::finding_source::TreeBlobs;
use crate::source_lines::SourceLines;
use crate::tokenizer;
use crate::word_syntax;

pub(super) struct Destination {
    pub(super) path:   String,
    pub(super) module: String,
}

#[derive(Default)]
struct Modules {
    children: HashMap<String, bool>,
    tests:    Vec<(String, String)>,
}

pub(super) fn read(
    source: &mut FindingSource<'_>,
    commit: &str,
) -> Result<HashMap<String, Destination>, Box<dyn Error>> {
    let TreeBlobs::Listed(entries) = source.tree(commit)? else {
        return Err(format!("cannot read test file tree {commit}").into());
    };
    let entries = Rc::clone(entries);
    let mut pending = Vec::new();
    for path in entries.keys() {
        let Some((folder, name)) = path.rsplit_once('/') else {
            continue;
        };
        if !matches!(name, "lib.rs" | "main.rs")
            || folder != "src"
                && !folder
                    .strip_suffix("/src")
                    .is_some_and(|parent| entries.contains_key(&format!("{parent}/Cargo.toml")))
        {
            continue;
        }
        if name == "lib.rs" || !entries.contains_key(&format!("{folder}/lib.rs")) {
            pending.push((path.clone(), true));
        }
    }
    let mut choices = HashMap::new();
    let mut visited = HashSet::new();
    while let Some((path, root)) = pending.pop() {
        if !visited.insert(path.clone()) {
            continue;
        }
        let Ok(SourceText::Utf8(file)) = source.source(&entries[&path].object) else {
            continue;
        };
        let Some(modules) = scan_source(&file.lines, root) else {
            continue;
        };
        let Some((folder, name)) = path.rsplit_once('/') else {
            continue;
        };
        let base = if root || name == "mod.rs" {
            folder
        } else {
            path.trim_end_matches(".rs")
        };
        for (child, safe) in modules.children {
            if !safe || root && child == "bin" {
                continue;
            }
            for candidate in [
                format!("{base}/{child}.rs"),
                format!("{base}/{child}/mod.rs"),
            ] {
                if entries.contains_key(&candidate)
                    && !entries.contains_key(&format!("{base}/{child}/Cargo.toml"))
                {
                    pending.push((candidate, false));
                }
            }
        }
        for (module, literal) in modules.tests {
            let test = if literal.is_empty() {
                format!("{base}/{module}.rs")
            } else {
                format!("{folder}/{literal}")
            };
            if test.ends_with("_tests.rs") && entries.contains_key(&test) {
                choices
                    .entry(test)
                    .and_modify(|choice| *choice = None)
                    .or_insert_with(|| {
                        Some(Destination {
                            path: path.clone(),
                            module,
                        })
                    });
            }
        }
    }
    Ok(choices
        .into_iter()
        .filter_map(|(path, choice)| choice.map(|value| (path, value)))
        .collect())
}

#[cfg(test)]
fn scan(text: &str, root: bool) -> Option<Modules> {
    scan_source(&SourceLines::from(text.to_owned()), root)
}

fn scan_source(source: &SourceLines, root: bool) -> Option<Modules> {
    let reading = tokenizer::read_with_comments(&source.text().chars().collect::<Vec<_>>());
    let items = enclosing_items::read(source, &reading.tokens).ok()?;
    let words = word_syntax::plain_words(&reading.tokens);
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
    match word_syntax::word(words, 0) {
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
