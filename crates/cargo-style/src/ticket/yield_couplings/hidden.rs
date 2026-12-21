//! Find module references that a direct name search can miss.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::ops::Range;
use std::path::PathBuf;

use super::Snapshot;
use super::stems;
use crate::module_sites;
use crate::module_sites::FileModule;
use crate::rename_classifiers::FileRename;
use crate::tip_view;
use crate::word_syntax;

pub(super) fn paths<'a>(
    snapshot: &Snapshot<'_>,
    name: &str,
    renames: impl Iterator<Item = &'a FileRename>,
    mounted: &[String],
) -> Vec<String> {
    let root = PathBuf::from(tip_view::join_repo(name, "src"));
    let mut reasons = Vec::new();
    let mut names = BTreeSet::new();
    let mut parents = BTreeSet::new();
    for moved in renames {
        names.extend(stems(moved));
        match FileModule::for_path(&moved.old, &root) {
            FileModule::Crate { mut path } => {
                path.pop();
                parents.insert(path);
            },
            FileModule::Outside(_) => {
                reasons.push(format!("{} is not a module file of {name}", moved.old));
            },
        }
    }
    let local = snapshot
        .tip
        .rust_paths()
        .filter(|path| snapshot.tip.crate_of(path) == name);
    let mut seen = BTreeSet::new();
    for path in local
        .chain(mounted.iter().map(String::as_str))
        .filter(|path| seen.insert(*path))
    {
        let Ok(words) = snapshot.words(path) else {
            reasons.push(format!("{path} does not tokenize"));
            continue;
        };
        for word in ["include", "macro", "macro_rules"] {
            if words.iter().any(|item| item == word) {
                reasons.push(format!("{path} holds {word}"));
            }
        }
        if !words.iter().any(|word| word == "use") {
            continue;
        }
        let starts = word_syntax::code_item_starts(&words);
        let trees = module_sites::use_trees(&words, &starts);
        let mut unread = false;
        for span in use_spans(&words) {
            let declaration = &words[span.clone()];
            if declaration.iter().any(|word| word == "pub") {
                for module in &names {
                    if declaration.iter().any(|word| word == *module) {
                        reasons.push(format!("{path} re-exports {module}"));
                    }
                }
            }
            unread |= span
                .into_iter()
                .any(|index| words[index] == "*" && !trees.prefixes.contains_key(&index));
        }
        if unread {
            reasons.push(format!("{path} holds a glob use that the scan cannot read"));
        }
        let globs = trees
            .prefixes
            .iter()
            .filter(|(index, _)| words[**index] == "*");
        let home = FileModule::for_path(path, &root);
        let modules = word_syntax::inline_modules(&words, &starts);
        for (&index, prefix) in globs {
            let inline = word_syntax::enclosing(&modules, index)
                .into_iter()
                .map(|module| module.name);
            if !mounted.iter().any(|file| file == path)
                && let Ok(sources) = module_sites::glob_sources(prefix, &home, inline)
            {
                for source in sources {
                    if parents.contains(&source) {
                        let target = std::iter::once("crate")
                            .chain(source.iter().map(String::as_str))
                            .collect::<Vec<_>>()
                            .join("::");
                        reasons.push(format!("{path} glob-imports {target}"));
                    }
                }
            } else {
                reasons.push(format!(
                    "{path} holds a glob use that the scan cannot resolve"
                ));
            }
        }
    }
    reasons
}

// Include attributes and restricted visibility even when the use tree fails to parse.
fn use_spans(words: &[String]) -> Vec<Range<usize>> {
    let attributes = word_syntax::attribute_spans(words)
        .into_iter()
        .map(|(start, end)| (end, start))
        .collect::<BTreeMap<_, _>>();
    let opening = word_syntax::delimiter_ends(words)
        .into_iter()
        .map(|(start, end)| (end, start))
        .collect::<BTreeMap<_, _>>();
    let mut spans = Vec::new();
    let mut end = words.len();
    for (index, word) in words.iter().enumerate().rev() {
        if word == ";" {
            end = index + 1;
        }
        if word != "use" {
            continue;
        }
        let mut start = index;
        let visibility = if index > 0 && words[index - 1] == ")" {
            opening.get(&(index - 1)).copied().unwrap_or_default()
        } else {
            index
        };
        if visibility > 0 && words[visibility - 1] == "pub" {
            start = visibility - 1;
        }
        while let Some(&previous) = attributes.get(&start) {
            start = previous;
        }
        spans.push(start..end);
    }
    spans.reverse();
    spans
}
