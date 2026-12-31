//! Recognize the file and name changes authorized by a finding.

use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;

use fancy_regex::Error;
use fancy_regex::Regex;

use super::constants::CASE_INSENSITIVE_RUST_FILE;
use super::constants::MOVE_DESTINATION;
use super::constants::PYTHON_SPACE;
use super::file_rename;
use super::file_rename::FileMoveParse;
use super::file_rename::FileRenamePlan;
use super::qualified_rename::QualifiedRename;
use super::qualified_rename::QualifiedRenameApproval;
use crate::binding::NameChangePolicy;
use crate::binding::SingleNameChange;
use crate::ledger_read::FindingEdit;
use crate::ledger_read::FindingKind;
use crate::tokenizer;
use crate::unicode_tables::WORD;
use crate::word_syntax;

/// The file or item rename described by a finding.
pub(crate) enum RenameIntent<'a> {
    FileMoves(FileRenamePlan),
    Qualified(QualifiedRename<'a>),
    Binding { old: &'a str, new: &'a str },
    Unparsed,
    OtherKind,
}

impl<'a> RenameIntent<'a> {
    pub(crate) fn read(path: &str, edit: &'a FindingEdit) -> Self {
        if !matches!(edit.kind, FindingKind::Rename) {
            return Self::OtherKind;
        }
        match FileRenamePlan::read(path, edit) {
            FileMoveParse::Parsed(plan) => return Self::FileMoves(plan),
            FileMoveParse::Invalid => return Self::Unparsed,
            FileMoveParse::NotFileMove => {},
        }
        let target = item_target(&edit.after);
        if target && !item_target(&edit.before) {
            return Self::Unparsed;
        }
        if let QualifiedRenameApproval::Approved(rename) = QualifiedRename::read(edit) {
            return Self::Qualified(rename);
        }
        if (target
            || edit
                .before
                .contains(['(', ')', ':', '=', '{', '}', '[', ']', '.']))
            && let SingleNameChange::Changed { old, new } =
                SingleNameChange::read(&edit.before, &edit.after, NameChangePolicy::Refactor)
        {
            Self::Binding { old, new }
        } else {
            Self::Unparsed
        }
    }
}

/// The source reads required by a finding's edit.
pub(crate) enum FindingChange<'a> {
    FileMoves(FileRenamePlan),
    QualifiedRename { old: &'a str },
    ModuleOwners,
    RecordedPaths,
}

/// The pattern for instructions that name the file in a change.
pub(crate) struct RenameClassifiers {
    any_file_rename:   Regex,
    split_destination: Regex,
}

impl RenameClassifiers {
    pub(crate) fn new() -> Result<Self, Error> {
        Ok(Self {
            any_file_rename:   Regex::new(&format!(
                r"(?i)rename ({CASE_INSENSITIVE_RUST_FILE}) to {CASE_INSENSITIVE_RUST_FILE}"
            ))?,
            split_destination: Regex::new(&format!(
                "(?i){}",
                MOVE_DESTINATION
                    .replace("{file}", CASE_INSENSITIVE_RUST_FILE)
                    .replace("{space}", PYTHON_SPACE)
            ))?,
        })
    }

    pub(crate) fn split_destinations(
        &self,
        path: &str,
        edit: &FindingEdit,
    ) -> Result<Vec<String>, Error> {
        if !matches!(edit.kind, FindingKind::Restructure) {
            return Ok(Vec::new());
        }
        let folder = Path::new(path).parent().unwrap_or_else(|| Path::new(""));
        let mut seen = HashSet::new();
        self.split_destination
            .captures_iter(&edit.after)
            .filter_map(|matched| match matched {
                Ok(matched) => {
                    let name = matched.get(1)?.as_str();
                    let destination = split_destination(folder, name);
                    seen.insert(destination.clone())
                        .then(|| Ok(destination.to_string_lossy().into_owned()))
                },
                Err(error) => Some(Err(error)),
            })
            .collect()
    }

    pub(crate) fn classify<'a>(
        &self,
        path: &'a str,
        edit: &'a FindingEdit,
    ) -> Result<FindingChange<'a>, Error> {
        match edit.kind {
            FindingKind::Rename => {
                if let FileMoveParse::Parsed(plan) = FileRenamePlan::read(path, edit)
                    && !plan.has_reused_paths()
                {
                    return Ok(FindingChange::FileMoves(plan));
                }
                if let QualifiedRenameApproval::Approved(rename) = QualifiedRename::read(edit) {
                    return Ok(FindingChange::QualifiedRename { old: rename.old });
                }
                for matched in self.any_file_rename.captures_iter(&edit.after) {
                    let matched = matched?;
                    let (Some(instruction), Some(old)) = (matched.get(0), matched.get(1)) else {
                        continue;
                    };
                    let preceded_by_word_or_path = edit.after[..instruction.start()]
                        .chars()
                        .next_back()
                        .is_some_and(|character| {
                            matches!(character, '/' | '.' | '-')
                                || tokenizer::in_table(WORD, character)
                        });
                    if !preceded_by_word_or_path
                        && file_rename::file_prefix(path, old.as_str()).is_some()
                    {
                        return Ok(FindingChange::ModuleOwners);
                    }
                }
                Ok(FindingChange::RecordedPaths)
            },
            FindingKind::Restructure if matches!(path.rsplit_once('.'), Some((_, "rs"))) => {
                Ok(FindingChange::ModuleOwners)
            },
            FindingKind::Restructure | FindingKind::Type | FindingKind::Other(_) => {
                Ok(FindingChange::RecordedPaths)
            },
        }
    }
}

fn split_destination(folder: &Path, name: &str) -> PathBuf {
    let Some((first, _)) = name.split_once('/') else {
        return folder.join(name);
    };
    let source = folder.ancestors().find(|path| path.ends_with("src"));
    if let Some(crate_folder) = source.and_then(Path::parent)
        && matches!(first, "src" | "tests" | "benches" | "examples")
    {
        return crate_folder.join(name);
    }
    if let Some(ancestor) = folder
        .ancestors()
        .find(|path| path.ends_with(first))
        .and_then(Path::parent)
    {
        return ancestor.join(name);
    }
    source.map_or_else(|| PathBuf::from(name), |source| source.join(name))
}

fn item_target(edit: &str) -> bool {
    let target = edit.trim_matches(tokenizer::python_space);
    let mut components = target.strip_prefix("::").unwrap_or(target).rsplit("::");
    components.next().is_some_and(word_syntax::identifier)
        && components.all(|owner| !owner.starts_with("r#") && word_syntax::identifier(owner))
}

/// The module name of a Rust file whose path can end with mod.rs.
pub(crate) fn module_name(path: &str) -> &str {
    if filename(path) == "mod.rs" {
        let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
        filename(parent)
    } else {
        stem(path)
    }
}

pub(crate) fn filename(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
}

pub(crate) fn stem(path: &str) -> &str {
    Path::new(path)
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("")
}

#[cfg(test)]
mod tests {
    use fancy_regex::Error;

    use super::RenameClassifiers;
    use crate::ledger_read::FindingEdit;
    use crate::ledger_read::FindingKind;

    #[test]
    fn split_destinations_keep_the_first_resolved_path() -> Result<(), Error> {
        let edit = FindingEdit {
            kind: FindingKind::Restructure,
            before: String::new(),
            after: concat!(
                "Move Item to helper.rs. Move Item to project/helper.rs. Move Item to src/scan.rs. ",
                "Move Item to tests/check.rs. Move Item to benches/check.rs. Move Item to examples/check.rs. ",
                "Move Item to cargo-port/src/root.rs. Move Item to scan/other.rs.",
            ).to_owned(),
        };
        assert_eq!(
            RenameClassifiers::new()?
                .split_destinations("crates/cargo-port/src/project/info.rs", &edit)?,
            [
                "crates/cargo-port/src/project/helper.rs",
                "crates/cargo-port/src/scan.rs",
                "crates/cargo-port/tests/check.rs",
                "crates/cargo-port/benches/check.rs",
                "crates/cargo-port/examples/check.rs",
                "crates/cargo-port/src/root.rs",
                "crates/cargo-port/src/scan/other.rs",
            ]
        );
        Ok(())
    }

    #[test]
    fn split_paths_use_the_nearest_named_folder_or_crate_root() -> Result<(), Error> {
        let reader = RenameClassifiers::new()?;
        for (path, name, destination) in [
            (
                "crates/port/src/scan/recurse.rs",
                "collect.rs",
                "crates/port/src/scan/collect.rs",
            ),
            (
                "crates/port/src/scan.rs",
                "src/collect.rs",
                "crates/port/src/collect.rs",
            ),
            (
                "crates/port/src/tests/a.rs",
                "tests/b.rs",
                "crates/port/tests/b.rs",
            ),
            (
                "crates/port/src/scan.rs",
                "benches/collect.rs",
                "crates/port/benches/collect.rs",
            ),
            (
                "crates/port/src/scan.rs",
                "examples/collect.rs",
                "crates/port/examples/collect.rs",
            ),
            (
                "crates/port/src/scan.rs",
                "crates/port/src/collect.rs",
                "crates/port/src/collect.rs",
            ),
            (
                "crates/port/src/scan/nested/scan/a.rs",
                "scan/b.rs",
                "crates/port/src/scan/nested/scan/b.rs",
            ),
            (
                "crates/outer/src/inner/src/a.rs",
                "new/b.rs",
                "crates/outer/src/inner/src/new/b.rs",
            ),
            ("tools/nested/a.rs", "tools/b.rs", "tools/b.rs"),
            ("tools/nested/a.rs", "support/b.rs", "support/b.rs"),
            ("src/a.rs", "tests/b.rs", "tests/b.rs"),
        ] {
            let edit = FindingEdit {
                kind:   FindingKind::Restructure,
                before: String::new(),
                after:  format!("Move the function into {name}."),
            };
            assert_eq!(
                reader.split_destinations(path, &edit)?,
                [destination],
                "{path} {name}"
            );
        }
        let edit = FindingEdit {kind: FindingKind::Restructure, before: String::new(),after: "Move language_enrichment_job unchanged into scan/language_stats/collect.rs beside language_measurement_job.".to_owned()};
        assert_eq!(
            reader.split_destinations("crates/cargo-port/src/enrichment.rs", &edit)?,
            ["crates/cargo-port/src/scan/language_stats/collect.rs"]
        );
        Ok(())
    }
}
