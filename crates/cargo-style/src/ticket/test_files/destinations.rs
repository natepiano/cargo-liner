//! Follow external module declarations from each crate root at one commit.

use std::collections::HashMap;
use std::collections::HashSet;
use std::error::Error;
use std::rc::Rc;

use crate::finding_source::FindingSource;
use crate::finding_source::SourceText;
use crate::finding_source::TreeBlobs;
use crate::tokenizer;
use crate::tokenizer::TokenKind;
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
        let Some(modules) = scan(file.lines.text(), root) else {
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

fn scan(text: &str, root: bool) -> Option<Modules> {
    let reading = tokenizer::read_with_comments(&text.chars().collect::<Vec<_>>());
    if reading
        .tokens
        .iter()
        .any(|token| token.kind == TokenKind::Unknown)
    {
        return None;
    }
    let words = word_syntax::plain_words(&reading.tokens);
    let ends = word_syntax::delimiter_ends(&words);
    let mut modules = Modules::default();
    let mut cursor = 0;
    let mut start = 0;
    let mut safe = true;
    while cursor < words.len() {
        match words[cursor].as_str() {
            "#" => {
                let inner = word_syntax::word(&words, cursor + 1) == "!";
                let bracket = cursor + 1 + usize::from(inner);
                let end = *ends.get(&bracket)?;
                let inert = attribute(&words[bracket + 1..end], inner);
                if inner {
                    if !root && !inert {
                        return None;
                    }
                    start = end + 1;
                } else {
                    safe &= inert
                        && !reading.comments.iter().any(|comment| {
                            cursor < comment.token_position && comment.token_position <= end
                        });
                }
                cursor = end;
            },
            "mod" if word_syntax::word(&words, cursor + 2) == ";" => {
                let name = &words[cursor + 1];
                if !word_syntax::identifier(name) {
                    return None;
                }
                modules
                    .children
                    .entry(name.clone())
                    .and_modify(|allowed| *allowed &= safe)
                    .or_insert(safe);
                if let Some(literal) = test_path(&words[start..cursor]) {
                    modules.tests.push((name.clone(), literal));
                }
            },
            "(" | "[" => cursor = *ends.get(&cursor)?,
            "{" | ";" => {
                if words[cursor] == "{" {
                    cursor = *ends.get(&cursor)?;
                }
                start = cursor + 1;
                safe = true;
            },
            "}" | "]" | ")" => return None,
            _ => {},
        }
        cursor += 1;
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
