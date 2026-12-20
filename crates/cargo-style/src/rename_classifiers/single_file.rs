//! Read a single approved move for a ledger decision.

use std::path::Path;
use std::sync::LazyLock;

use fancy_regex::Error;
use fancy_regex::Regex;

use super::classification;
use super::constants::CASE_INSENSITIVE_RUST_FILE;
use super::constants::PYTHON_SPACE;
use super::constants::RUST_FILE;
use super::file_rename;
use super::file_rename::FileRename;
use crate::binding;
use crate::ledger_read::FindingKind;

pub(crate) struct NoFileRename;

pub(crate) fn file_rename(
    kind: &FindingKind,
    path: &str,
    after: &str,
) -> Result<FileRename, NoFileRename> {
    if !matches!(kind, FindingKind::Rename) {
        return Err(NoFileRename);
    }
    let patterns = PATTERNS.as_ref().map_err(|_| NoFileRename)?;
    let captures = patterns
        .rename
        .captures(after)
        .map_err(|_| NoFileRename)?
        .ok_or(NoFileRename)?;
    let old = captures.get(1).ok_or(NoFileRename)?.as_str();
    let target = captures.get(2).ok_or(NoFileRename)?;
    let new = target.as_str();
    let prefix = file_rename::file_prefix(path, old).ok_or(NoFileRename)?;
    if Path::new(old).parent() != Path::new(new).parent()
        || old == new
        || [old, new]
            .into_iter()
            .map(classification::stem)
            .any(|name| matches!(name, "lib" | "main" | "mod") || !binding::local_name(name))
        || patterns
            .names_other_change(&after[target.end()..])
            .unwrap_or(true)
    {
        return Err(NoFileRename);
    }
    Ok(FileRename {
        old: path.to_owned(),
        new: format!("{prefix}{new}"),
    })
}

struct MovePatterns {
    rename:          Regex,
    second_pair:     Regex,
    movement:        Regex,
    separator:       Regex,
    negated_verb:    Regex,
    negated_subject: Regex,
    subject_end:     Regex,
    negated_object:  Regex,
    negated_noun:    Regex,
    noun_end:        Regex,
}

static PATTERNS: LazyLock<Result<MovePatterns, Error>> = LazyLock::new(MovePatterns::compile);

impl MovePatterns {
    fn compile() -> Result<Self, Error> {
        let file = CASE_INSENSITIVE_RUST_FILE;
        let lead = r"no(?!\s+(?:longer|more|less|fewer|later|sooner|doubt|matter)\b)";
        let noun = r"(?:definitions?|items?|types?|behaviou?r|code|functions?|methods?|impls?|tests?|helpers?|facades?|splits?)";
        let phrase = format!(r"{lead}(?:\s+[\w-]+){{0,3}}?\s+{noun}");
        let end = r"\s*(?:[.;]|\z)";
        let insensitive = |pattern: &str| {
            Regex::new(&format!(
                "(?i){}",
                pattern.replace('i', "[iİı]").replace(r"\s", PYTHON_SPACE)
            ))
        };
        Ok(Self {
            rename:          Regex::new(&format!(
                r"\ARename ({RUST_FILE}) to ({RUST_FILE})(?=\z|{PYTHON_SPACE}|[;,:)]|\.(?:{PYTHON_SPACE}|\z))"
            ))?,
            second_pair:     insensitive(&format!(r"{file}\s+to\s+{file}"))?,
            movement:        insensitive(
                r"(?<![\w-])(?:mov(?:e|es|ed|ing)|split(?:s|ting)?|merg(?:e|es|ed|ing))(?![\w-])",
            )?,
            separator:       insensitive(r"[.;:,()]|\b(?:and|but|then)\b")?,
            negated_verb:    insensitive(
                r"(?:\b(?:does|do|did|will|shall|must|should|may|can|could|would)\s+not|n't|\bcannot|\bnever|\bwithout)\s*\z",
            )?,
            negated_subject: insensitive(&format!(r"\A\s*(?:nothing|none|{phrase})\s*\z"))?,
            subject_end:     insensitive(&format!(
                r"\A(?:\s+(?:into|out|from|to|between|across|within)\b|{end})"
            ))?,
            negated_object:  insensitive(&format!(r"\A\s+{phrase}{end}"))?,
            negated_noun:    insensitive(&format!(r"\A\s*{lead}(?:\s+[\w-]+){{0,3}}\s*\z"))?,
            noun_end:        insensitive(r"\A\s+(?:is|are|was|were)\b")?,
        })
    }

    fn names_other_change(&self, rest: &str) -> Result<bool, Error> {
        if self.second_pair.is_match(rest)? {
            return Ok(true);
        }
        let mut separators = self.separator.find_iter(rest).peekable();
        let mut start = 0;
        for movement in self.movement.find_iter(rest) {
            let movement = movement?;
            while let Some(mark) = separators.peek() {
                if mark.as_ref().is_ok_and(|m| m.end() > movement.start()) {
                    break;
                }
                if let Some(mark) = separators.next() {
                    start = mark?.end();
                }
            }
            let clause = &rest[start..movement.start()];
            let tail = &rest[movement.end()..];
            if !(self.negated_verb.is_match(clause)?
                || self.negated_subject.is_match(clause)? && self.subject_end.is_match(tail)?
                || self.negated_noun.is_match(clause)? && self.noun_end.is_match(tail)?
                || self.negated_object.is_match(tail)?)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
