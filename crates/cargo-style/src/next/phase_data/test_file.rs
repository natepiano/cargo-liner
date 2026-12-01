//! Decide whether a whole file is test code of its package, as Python `test_file` does.

use std::collections::HashMap;
use std::collections::HashSet;

use toml::Table;
use toml::Value;

use super::PhaseDataFailure;
use super::base_tree::BaseTree;
use crate::finding_source::FindingSource;
use crate::sites;
use crate::tip_view;
use crate::tokenizer;
use crate::tokenizer::Token;
use crate::word_syntax;

/// Each file whose out-of-line `mod` loads a module file, with whether a `#[cfg(test)]` item
/// holds that `mod`.
type Declarations = HashMap<String, Vec<(String, bool)>>;

/// Whether the file is under the package's `tests/` folder, or is a module file that every
/// declaring `mod` gates to tests, directly or through a declaring file that is such a module
/// file. The answer is no when the package's module tree cannot be read.
pub(super) fn test_file(
    source: &mut FindingSource<'_>,
    tree: &BaseTree<'_>,
    path: &str,
) -> Result<bool, PhaseDataFailure> {
    let member = tree.crate_of(path);
    let Some(manifest) = crate_manifest(source, tree, member)? else {
        return Ok(false);
    };
    if !matches!(manifest.get("package"), Some(Value::Table(package)) if !package.contains_key("build"))
    {
        return Ok(false);
    }
    let mut files = Vec::new();
    for file in tree
        .paths()
        .filter(|file| tip_view::is_rust_path(file) && tree.crate_of(file) == member)
    {
        files.push((
            file.to_owned(),
            word_syntax::plain_words(&tokens(&tree.text(source, file)?)),
        ));
    }
    if files.iter().any(|(_, words)| unreadable_modules(words)) {
        return Ok(false);
    }
    let relative = if member == "." {
        Some(path)
    } else {
        path.strip_prefix(member)
            .and_then(|rest| rest.strip_prefix('/'))
    };
    if relative.and_then(|relative| relative.split('/').next()) == Some("tests") {
        return Ok(true);
    }
    let declarations = declarations(&files);
    let root = tip_view::join_repo(member, "src");
    let mut seen = HashSet::from([path.to_owned()]);
    Ok(test_module(path, &root, &declarations, &mut seen))
}

/// The package manifest, or none when the proof cannot read the package's module tree from it.
fn crate_manifest(
    source: &mut FindingSource<'_>,
    tree: &BaseTree<'_>,
    member: &str,
) -> Result<Option<Table>, PhaseDataFailure> {
    let path = tip_view::join_repo(member, "Cargo.toml");
    if !tree.contains(&path) {
        return Ok(None);
    }
    let Ok(manifest) = sites::read_toml_1_0(&tree.text(source, &path)?) else {
        return Ok(None);
    };
    let listed = ["bin", "example", "test", "bench"]
        .iter()
        .filter_map(|kind| manifest.get(*kind).and_then(Value::as_array))
        .flatten();
    let sets_path = manifest.get("lib").into_iter().chain(listed).any(|target| {
        target
            .as_table()
            .is_some_and(|table| table.contains_key("path"))
    });
    let stops_discovery = manifest
        .get("package")
        .and_then(Value::as_table)
        .is_some_and(|package| {
            [
                "autolib",
                "autobins",
                "autoexamples",
                "autotests",
                "autobenches",
            ]
            .iter()
            .any(|key| package.get(*key) == Some(&Value::Boolean(false)))
        });
    if sets_path || stops_discovery {
        return Ok(None);
    }
    let main = tip_view::join_repo(member, "src/main.rs");
    if tree.contains(&tip_view::join_repo(member, "src/lib.rs"))
        && tree.contains(&main)
        && tokens(&tree.text(source, &main)?)
            .iter()
            .any(|token| token.value == "mod")
    {
        return Ok(None);
    }
    Ok(Some(manifest))
}

fn tokens(text: &str) -> Vec<Token> {
    tokenizer::read_with_comments(&text.chars().collect::<Vec<_>>()).tokens
}

/// Whether a file can move or make modules that the proof does not read: a `macro` or `include`
/// word, a `path` attribute, or a `mod` in a macro token tree.
fn unreadable_modules(words: &[String]) -> bool {
    words
        .iter()
        .any(|word| word == "macro" || word == "include")
        || word_syntax::attribute_spans(words)
            .into_iter()
            .any(|(begin, end)| {
                words
                    .iter()
                    .take(end)
                    .skip(begin)
                    .any(|word| word == "path")
            })
        || word_syntax::macro_spans(words, &word_syntax::delimiter_ends(words))
            .into_iter()
            .any(|(start, end)| words.iter().take(end).skip(start).any(|word| word == "mod"))
}

/// The module files that each out-of-line `mod name;` can load, beside the file or in its
/// folder, under the inline modules that hold it.
fn declarations(files: &[(String, Vec<String>)]) -> Declarations {
    let mut declarations = Declarations::new();
    for (file, words) in files {
        let ends = word_syntax::delimiter_ends(words);
        let tests = word_syntax::cfg_test_items(words);
        let count = words.len().saturating_sub(2);
        let inline: Vec<(usize, usize, &str)> = (0..count)
            .filter(|&index| words[index] == "mod" && words[index + 2] == "{")
            .filter_map(|index| {
                ends.get(&(index + 2))
                    .map(|&end| (index, end, words[index + 1].as_str()))
            })
            .collect();
        let (folder, name) = file.rsplit_once('/').unwrap_or((".", file));
        let stem = name.strip_suffix(".rs").unwrap_or(name);
        for index in (0..count).filter(|&index| {
            words[index] == "mod"
                && words[index + 2] == ";"
                && word_syntax::identifier(&words[index + 1])
        }) {
            let gated = tests
                .iter()
                .any(|&(start, end)| start <= index && index < end);
            for base in [folder.to_owned(), tip_view::join_repo(folder, stem)] {
                let target = inline
                    .iter()
                    .filter(|&&(start, end, _)| start < index && index < end)
                    .map(|&(_, _, module)| module)
                    .chain([words[index + 1].as_str()])
                    .fold(base, |parent, part| tip_view::join_repo(&parent, part));
                for loaded in [
                    format!("{target}.rs"),
                    tip_view::join_repo(&target, "mod.rs"),
                ] {
                    declarations
                        .entry(loaded)
                        .or_default()
                        .push((file.clone(), gated));
                }
            }
        }
    }
    declarations
}

/// Whether a module file under the crate's `src` folder has a declaration, and each declaring
/// file gates it or is itself such a module file.
fn test_module(
    file: &str,
    root: &str,
    declarations: &Declarations,
    seen: &mut HashSet<String>,
) -> bool {
    let Some(relative) = file
        .strip_prefix(root)
        .and_then(|rest| rest.strip_prefix('/'))
        .filter(|_| tip_view::is_rust_path(file))
    else {
        return false;
    };
    let (folders, name) = relative.rsplit_once('/').unwrap_or(("", relative));
    let stem = name.strip_suffix(".rs").unwrap_or(name);
    if folders.split('/').next() == Some("bin")
        || (folders.is_empty() && matches!(stem, "lib" | "main" | "mod"))
    {
        return false;
    }
    let Some(parents) = declarations.get(file) else {
        return false;
    };
    parents.iter().all(|(parent, gated)| {
        *gated || {
            if seen.contains(parent) {
                false
            } else {
                seen.insert(parent.clone());
                let module = test_module(parent, root, declarations, seen);
                seen.remove(parent);
                module
            }
        }
    })
}
