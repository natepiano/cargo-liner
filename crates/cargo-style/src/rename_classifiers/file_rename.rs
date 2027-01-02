//! Read a finding's complete file rename instruction.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::collections::HashSet;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::sync::OnceLock;

use fancy_regex::Captures;
use fancy_regex::Error;
use fancy_regex::Regex;

use super::classification;
use super::constants::CASE_INSENSITIVE_RUST_FILE;
use super::constants::END_OF_RENAME;
use super::constants::FILE_INSTRUCTION_VERB;
use super::constants::PAIR_SEPARATOR;
use super::constants::PYTHON_SPACE;
use super::constants::REFERENCE_NAME;
use super::constants::REFERENCE_SEPARATOR;
use super::constants::REFERENCE_TARGET;
use super::constants::RENAME_DESCRIPTION;
use super::constants::RENAME_FILE_PAIR;
use super::constants::RENAME_VERB;
use super::constants::RUST_FILE;
use super::constants::SENTENCE_SEPARATOR;
use crate::binding;
use crate::ledger_read::FindingEdit;
use crate::ledger_read::FindingFollow;
use crate::ledger_read::FindingKind;
use crate::tokenizer;

#[cfg(test)]
#[path = "file_rename_tests.rs"]
mod tests;

pub(crate) enum SourcePresence {
    AllPresent,
    Missing,
}

impl From<SourcePresence> for bool {
    fn from(value: SourcePresence) -> Self { matches!(value, SourcePresence::AllPresent) }
}

pub(crate) enum SourceCheck {
    CurrentFileOnly,
    IncludeRenameSources,
}

impl From<SourceCheck> for bool {
    fn from(value: SourceCheck) -> Self { matches!(value, SourceCheck::IncludeRenameSources) }
}

// Match PurePosixPath for repository paths. Keep each parent component.
fn source_path(path: &str) -> Cow<'_, str> {
    if !path.contains("//") && !path.contains("./") && !path.ends_with("/.") {
        return Cow::Borrowed(path);
    }
    let result: PathBuf = Path::new(path)
        .components()
        .filter(|part| *part != Component::CurDir)
        .collect();
    Cow::Owned(result.to_string_lossy().into_owned())
}

/// The complete list of moves in instruction order.
pub(crate) struct FileRenamePlan {
    pub(crate) first:      FileRename,
    pub(crate) companions: Vec<FileRename>,
}

impl FileRenamePlan {
    pub(crate) fn read(path: &str, edit: &FindingEdit) -> FileMoveParse {
        read_instruction(path, edit).unwrap_or(FileMoveParse::Invalid)
    }

    pub(crate) fn source_check(path: &str, edit: &FindingEdit) -> SourceCheck {
        if matches!(edit.kind, FindingKind::Rename)
            && Path::new(path).extension().is_some_and(|ext| ext == "rs")
        {
            SourceCheck::IncludeRenameSources
        } else {
            SourceCheck::CurrentFileOnly
        }
    }

    pub(crate) fn source_presence(
        path: &str,
        follow: &FindingFollow,
        edit: &FindingEdit,
        mut exists: impl FnMut(&str) -> bool,
    ) -> SourcePresence {
        let path = source_path(path);
        if !exists(&path)
            || matches!(
                Self::source_check(&path, edit),
                SourceCheck::IncludeRenameSources
            ) && Self::missing_source(&path, follow, edit, exists).is_some()
        {
            SourcePresence::Missing
        } else {
            SourcePresence::AllPresent
        }
    }

    pub(crate) fn missing_source(
        path: &str,
        follow: &FindingFollow,
        edit: &FindingEdit,
        mut exists: impl FnMut(&str) -> bool,
    ) -> Option<String> {
        let path = match follow {
            FindingFollow::Followed { from_path, .. } if !from_path.is_empty() => {
                from_path.as_str()
            },
            FindingFollow::Followed { .. } | FindingFollow::NotFollowed {} => path,
        };
        let anchor = source_path(path);
        let path = anchor.as_ref();
        let parsed = match read_instruction(path, edit) {
            Ok(parsed) => parsed,
            Err(InstructionFailure::Compile) => return None,
            Err(InstructionFailure::Match) => FileMoveParse::Invalid,
        };
        if let FileMoveParse::Parsed(plan) = parsed {
            return std::iter::once(plan.first)
                .chain(plan.companions)
                .find_map(|moved| (!exists(&moved.old)).then_some(moved.old));
        }
        let before = edit.before.trim_matches(tokenizer::python_space);
        if !FILE_SIDE.regex().ok()?.is_match(before).ok()? {
            return None;
        }
        let name = before.trim_matches('`');
        let source = if file_prefix(path, name).is_some() {
            path.to_owned()
        } else {
            parent(path).join(name).to_string_lossy().into_owned()
        };
        (!exists(&source)).then_some(source)
    }

    pub(crate) fn moves(&self) -> impl Iterator<Item = &FileRename> {
        std::iter::once(&self.first).chain(&self.companions)
    }

    pub(crate) fn reused_paths<'a>(plans: impl IntoIterator<Item = &'a Self>) -> BTreeSet<&'a str> {
        let mut seen = HashSet::new();
        plans
            .into_iter()
            .flat_map(Self::moves)
            .flat_map(|moved| [moved.old.as_str(), moved.new.as_str()])
            .filter(|path| !seen.insert(*path))
            .collect()
    }

    pub(crate) fn has_reused_paths(&self) -> bool { !Self::reused_paths([self]).is_empty() }

    fn resolve(path: &str, first: NamedMove<'_>, others: &[NamedMove<'_>]) -> FileMoveParse {
        let named = || std::iter::once(first).chain(others.iter().copied());
        let Some((anchor, prefix)) =
            named().find_map(|pair| file_prefix(path, pair.old).map(|prefix| (pair.old, prefix)))
        else {
            return FileMoveParse::Invalid;
        };
        let folder = parent(path);
        let mut moves = named().map(|pair| pair.resolve(path, anchor, prefix, folder));
        let Some(Ok(first)) = moves.next() else {
            return FileMoveParse::Invalid;
        };
        let Ok(companions) = moves.collect::<Result<Vec<_>, _>>() else {
            return FileMoveParse::Invalid;
        };
        FileMoveParse::Parsed(Self { first, companions })
    }
}

pub(crate) enum FileMoveParse {
    /// The parser resolved all moves. Their paths can repeat.
    Parsed(FileRenamePlan),
    Invalid,
    NotFileMove,
}

/// The old and new paths of a move between sibling Rust files.
pub(crate) struct FileRename {
    pub(crate) old: String,
    pub(crate) new: String,
}

#[derive(Clone, Copy)]
struct NamedMove<'a> {
    old: &'a str,
    new: &'a str,
}

struct UnresolvedMove;

impl<'a> NamedMove<'a> {
    fn capture(captures: &Captures<'a>, instruction: &'a str) -> Option<(Self, &'a str)> {
        let moved = Self {
            old: captures.name("old")?.as_str(),
            new: captures.name("new")?.as_str(),
        };
        Some((moved, &instruction[captures.get(0)?.end()..]))
    }

    fn resolve(
        self,
        path: &str,
        anchor: &str,
        prefix: &str,
        folder: &Path,
    ) -> Result<FileRename, UnresolvedMove> {
        let old_file = self.old;
        let new_file = self.new;
        let (old, new) = if old_file == anchor && parent(old_file) == parent(new_file) {
            (path.to_owned(), format!("{prefix}{new_file}"))
        } else {
            let old = from_folder(old_file, folder);
            let new = from_folder(new_file, parent(&old));
            (old, new)
        };
        let old_stem = classification::stem(&old);
        let new_stem = classification::stem(&new);
        if (old_file == anchor && old != path)
            || parent(&old) != parent(&new)
            || old_stem == new_stem
            || [old_stem, new_stem].into_iter().any(|name| {
                matches!(name, "lib" | "main" | "mod")
                    || name.is_ascii() && !binding::local_name(name)
            })
        {
            return Err(UnresolvedMove);
        }
        Ok(FileRename { old, new })
    }
}

enum InstructionFailure {
    Compile,
    Match,
}

impl From<Error> for InstructionFailure {
    fn from(_: Error) -> Self { Self::Match }
}

struct InstructionPattern {
    expression: fn() -> String,
    compiled:   OnceLock<Result<Regex, Error>>,
}

impl InstructionPattern {
    const fn new(expression: fn() -> String) -> Self {
        Self {
            expression,
            compiled: OnceLock::new(),
        }
    }

    fn compile(&self) -> Result<Regex, Error> {
        Regex::new(&(self.expression)().replace(r"\s", PYTHON_SPACE))
    }

    fn regex(&self) -> Result<&Regex, InstructionFailure> {
        self.compiled
            .get_or_init(|| self.compile())
            .as_ref()
            .map_err(|_| InstructionFailure::Compile)
    }
}

fn rename_pair() -> String { RENAME_FILE_PAIR.replace("{file}", CASE_INSENSITIVE_RUST_FILE) }

static FIRST: InstructionPattern =
    InstructionPattern::new(|| format!(r"(?i)\A{RENAME_VERB}{}", rename_pair()));
static COMPANION: InstructionPattern = InstructionPattern::new(|| {
    format!(
        r"(?i)\A(?:{SENTENCE_SEPARATOR}{RENAME_VERB}|{PAIR_SEPARATOR}(?:{RENAME_VERB})?){}",
        rename_pair()
    )
});
static DESCRIPTION: InstructionPattern =
    InstructionPattern::new(|| format!("(?i){RENAME_DESCRIPTION}"));
static REFERENCE: InstructionPattern = InstructionPattern::new(|| {
    let target = REFERENCE_TARGET
        .replace("{file}", CASE_INSENSITIVE_RUST_FILE)
        .replace("{name}", REFERENCE_NAME);
    format!(
        r"(?i)\A(?:{SENTENCE_SEPARATOR}|{PAIR_SEPARATOR})(?:keep the\s+{REFERENCE_NAME}\s+cluster together and\s+)?update\s+{target}(?:{REFERENCE_SEPARATOR}{target})*(?:\s+[iİı]n\s+(?:\x60{CASE_INSENSITIVE_RUST_FILE}\x60|{CASE_INSENSITIVE_RUST_FILE}))?(?:\s+crate-w[iİı]de)?"
    )
});
static END: InstructionPattern = InstructionPattern::new(|| format!("(?i){END_OF_RENAME}"));
static FILE_VERB: InstructionPattern =
    InstructionPattern::new(|| format!("(?i){FILE_INSTRUCTION_VERB}"));
static FILE_SIDE: InstructionPattern =
    InstructionPattern::new(|| format!(r"\A(?:{RUST_FILE}|\x60{RUST_FILE}\x60)\z"));

fn read_instruction(path: &str, edit: &FindingEdit) -> Result<FileMoveParse, InstructionFailure> {
    if !matches!(edit.kind, FindingKind::Rename) {
        return Ok(FileMoveParse::NotFileMove);
    }
    // A file side contains a dot. An instruction verb requires a space.
    if !edit.before.contains('.')
        && !edit.after.contains('.')
        && !edit.after.contains(tokenizer::python_space)
    {
        return Ok(FileMoveParse::NotFileMove);
    }
    let instruction = edit.after.trim_matches(tokenizer::python_space);
    let Some(first) = FIRST.regex()?.captures(instruction)? else {
        return Ok(
            if FILE_VERB.regex()?.is_match(instruction)?
                || FILE_SIDE.regex()?.is_match(instruction)?
                || FILE_SIDE
                    .regex()?
                    .is_match(edit.before.trim_matches(tokenizer::python_space))?
            {
                FileMoveParse::Invalid
            } else {
                FileMoveParse::NotFileMove
            },
        );
    };
    let Some((first, mut rest)) = NamedMove::capture(&first, instruction) else {
        return Ok(FileMoveParse::Invalid);
    };
    if let Some(description) = DESCRIPTION.regex()?.find(rest)? {
        rest = &rest[description.end()..];
    }
    let mut companions = Vec::new();
    while !END.regex()?.is_match(rest)? {
        if let Some(pair) = COMPANION.regex()?.captures(rest)? {
            let Some((pair, tail)) = NamedMove::capture(&pair, rest) else {
                return Ok(FileMoveParse::Invalid);
            };
            companions.push(pair);
            rest = tail;
        } else if let Some(update) = REFERENCE.regex()?.find(rest)? {
            rest = &rest[update.end()..];
        } else {
            return Ok(FileMoveParse::Invalid);
        }
    }
    Ok(FileRenamePlan::resolve(path, first, &companions))
}

pub(super) fn file_prefix<'a>(path: &'a str, named: &str) -> Option<&'a str> {
    path.strip_suffix(named)
        .filter(|prefix| prefix.is_empty() || prefix.ends_with('/'))
}

fn parent(path: &str) -> &Path { Path::new(path).parent().unwrap_or_else(|| Path::new("")) }

fn from_folder(path: &str, folder: &Path) -> String {
    if path.contains('/') {
        path.to_owned()
    } else {
        folder.join(path).to_string_lossy().into_owned()
    }
}
