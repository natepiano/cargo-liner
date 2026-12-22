//! Compare the edits to one binding and its uses.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use super::ComparedSource;
use super::EditRefusal;
use super::visibility;
use super::visibility::CaptureEdit;
use crate::binding::alignment;
use crate::binding::alignment::Alignment;
use crate::binding::alignment::AlignmentProof;
use crate::binding::alignment::EditForm;
use crate::binding::comment_plan;
use crate::binding::comment_plan::CommentPlan;
use crate::binding::pairs::RenamePairs;
use crate::binding::patterns::BindingScope;
use crate::binding::scan;
use crate::binding::scan::BindingScan;
use crate::constants::NAME_MACROS;
use crate::module_sites;
use crate::rename_admission::BindingRename;
use crate::rename_admission::OwnedRename;
use crate::tokenizer::TokenKind;
use crate::word_syntax;

pub(super) enum EditProof<'a> {
    Applied(CommentPlan<'a>),
    InlineModule { parent_modules: Vec<String> },
    Unchanged,
}

#[derive(Default)]
pub(super) struct FileEdits<'a> {
    pub(super) checks:    BTreeMap<OwnedRename, Result<EditProof<'a>, EditRefusal>>,
    pub(super) explained: bool,
    pub(super) line_map:  BTreeMap<usize, usize>,
}

pub(super) fn compare<'a>(
    before: &ComparedSource,
    after: &ComparedSource,
    renames: &[BindingRename<'a>],
    pairs: &RenamePairs<'_>,
) -> FileEdits<'a> {
    let (ComparedSource::Present(Ok(original)), ComparedSource::Present(Ok(edited))) =
        (before, after)
    else {
        return FileEdits::default();
    };
    let alignment = alignment::binding_alignment(original, edited, pairs);
    let AlignmentProof::Proved(alignment) = alignment else {
        return FileEdits {
            checks: renames
                .iter()
                .map(|rename| (OwnedRename::from(rename), Err(EditRefusal::Unproved)))
                .collect(),
            ..FileEdits::default()
        };
    };
    let mut explained = vec![false; alignment.edits.len()];
    let mut results = renames
        .iter()
        .map(|rename| {
            (
                OwnedRename::from(rename),
                edit_proof(original, edited, rename, pairs, &alignment, &mut explained),
            )
        })
        .collect::<BTreeMap<_, _>>();

    let bad = comment_plan::mismatches(
        original,
        edited,
        &alignment.locations,
        results.values().filter_map(|outcome| match outcome {
            Ok(EditProof::Applied(plan)) => Some(plan),
            _ => None,
        }),
    );
    for result in results.values_mut() {
        if matches!(result, Ok(EditProof::Applied(plan)) if !plan.agrees(&bad)) {
            *result = Err(EditRefusal::Unproved);
        }
    }
    let mut line_map = BTreeMap::new();
    for (token, index) in original.tokens.iter().zip(alignment.locations) {
        if let Some(target) = index {
            line_map
                .entry(token.line)
                .or_insert(edited.tokens[target].line);
        }
    }
    FileEdits {
        checks: results,
        explained: original.comments.len() == edited.comments.len()
            && bad.is_empty()
            && explained.into_iter().all(|covered| covered),
        line_map,
    }
}

fn edit_proof<'a>(
    before: &BindingScan,
    after: &BindingScan,
    rename: &BindingRename<'a>,
    pairs: &RenamePairs<'_>,
    alignment: &Alignment,
    explained: &mut [bool],
) -> Result<EditProof<'a>, EditRefusal> {
    if let Some(declaration) = before.inline_module_declaration(rename) {
        return inline_module_edit(before, after, rename, pairs, alignment, declaration);
    }
    before.check_file_names(rename)?;
    let scope = before.locate(rename)?;
    let pair = pairs
        .index(rename.old, rename.new)
        .ok_or(EditRefusal::Unproved)?;
    let own = alignment
        .edits
        .iter()
        .enumerate()
        .filter(|(_, edit)| edit.pair == pair && scan::contains(&scope.ranges, edit.before))
        .collect::<Vec<_>>();
    if own.is_empty() {
        return Ok(EditProof::Unchanged);
    }
    if !own.iter().any(|(_, edit)| edit.before == scope.declaration) {
        return Err(EditRefusal::Unproved);
    }
    let comments =
        CommentPlan::read(before, after, &scope, rename).map_err(|_| EditRefusal::Unproved)?;
    let capture_edit = if own.iter().any(|(_, edit)| edit.form == EditForm::Capture) {
        CaptureEdit::Edited
    } else {
        CaptureEdit::Unchanged
    };
    before.check_visibility(&scope, rename, capture_edit)?;
    if own.iter().any(|(_, edit)| {
        edit.form == EditForm::Name
            && (!before.name_word(edit.before)
                || before.shorthand(edit.before)
                || !after.name_word(edit.after)
                || after.shorthand(edit.after))
    }) {
        return Err(EditRefusal::Unproved);
    }
    let targets = own
        .iter()
        .filter(|(_, edit)| edit.form != EditForm::Capture)
        .map(|(_, edit)| edit.after)
        .collect::<BTreeSet<_>>();
    let visible = visible_positions(alignment, &scope, own.iter().map(|(_, edit)| edit.after));
    if visible
        .iter()
        .any(|&index| after.word(index) == rename.old && after.name_word(index))
    {
        return Err(EditRefusal::MissedUse);
    }
    if visible.iter().any(|&index| {
        after.word(index) == rename.new && !targets.contains(&index) && after.name_word(index)
    }) {
        return Err(EditRefusal::Unproved);
    }
    if after
        .formats
        .intersection(&visible)
        .any(|&index| visibility::has_capture(after.word(index), rename.old))
    {
        return Err(EditRefusal::Unproved);
    }
    for (index, _) in own {
        explained[index] = true;
    }
    Ok(EditProof::Applied(comments))
}

fn inline_module_edit<'a>(
    before: &BindingScan,
    after: &BindingScan,
    rename: &BindingRename<'a>,
    pairs: &RenamePairs<'_>,
    alignment: &Alignment,
    declaration: usize,
) -> Result<EditProof<'a>, EditRefusal> {
    let current = alignment.locations[declaration].ok_or(EditRefusal::Unproved)?;
    if after.word(current) == rename.old {
        return Ok(EditProof::Unchanged);
    }
    let raw_old = format!("r#{}", rename.old);
    if after.lead(current) != "mod"
        || after.word(current) != rename.new
        || after.word(current + 1) != "{"
        || before.words.contains(&raw_old)
        || after
            .words
            .iter()
            .any(|word| scan::plain(word) == rename.old)
        || [before, after]
            .into_iter()
            .flat_map(|scan| &scan.words)
            .any(|word| NAME_MACROS.contains(&scan::plain(word)))
    {
        return Err(EditRefusal::Unproved);
    }
    let pair = pairs
        .index(rename.old, rename.new)
        .ok_or(EditRefusal::Unproved)?;
    let mentions = before
        .tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            (token.kind == TokenKind::Identifier && token.value == rename.old).then_some(index)
        });
    let edits = alignment.edits.iter().filter_map(|edit| {
        (edit.pair == pair && edit.form == EditForm::Name).then_some(edit.before)
    });
    if !mentions.eq(edits.clone()) {
        return Err(EditRefusal::Unproved);
    }
    let starts = word_syntax::code_item_starts(&before.words);
    let imports = module_sites::use_trees(&before.words, &starts);
    for index in edits.filter(|&index| index != declaration) {
        if (!imports.prefixes.contains_key(&index)
            && before.lead(index) != "::"
            && before.word(index + 1) != "::")
            || before
                .macros
                .iter()
                .any(|&(start, end)| start < index && index < end)
        {
            return Err(EditRefusal::Unproved);
        }
    }
    let modules = word_syntax::inline_modules(&before.words, &starts);
    let parent_modules = word_syntax::enclosing(&modules, declaration)
        .into_iter()
        .map(|module| module.name)
        .collect();
    Ok(EditProof::InlineModule { parent_modules })
}

fn visible_positions(
    alignment: &Alignment,
    scope: &BindingScope,
    edited: impl Iterator<Item = usize>,
) -> BTreeSet<usize> {
    scope
        .ranges
        .iter()
        .cloned()
        .flatten()
        .filter_map(|index| alignment.locations.get(index).copied().flatten())
        .chain(edited)
        .collect()
}
