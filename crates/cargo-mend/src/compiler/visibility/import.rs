use std::borrow::Cow;

use rustc_hir::PathSegment;
use rustc_hir::UseKind;
use rustc_hir::UsePath;
use rustc_hir::UseTree;
use rustc_span::Ident;
use rustc_span::Span;
use rustc_span::def_id::LocalDefId;
use rustc_span::kw::SelfLower;

#[derive(Clone, Copy)]
pub(super) enum ImportKind {
    Named(Ident),
    Glob,
}

/// One resolved binding with the full path through its enclosing groups.
pub(super) struct Import<'hir> {
    pub(super) def_id: LocalDefId,
    pub(super) kind:   ImportKind,
    pub(super) span:   Span,
    prefix:            &'hir UsePath<'hir>,
    segments:          Cow<'hir, [PathSegment<'hir>]>,
}

impl Import<'_> {
    pub(super) fn path(&self) -> UsePath<'_> {
        UsePath {
            segments: &self.segments,
            ..*self.prefix
        }
    }
}

pub(super) fn bindings(
    tree: UseTree<'_>,
    def_id: LocalDefId,
    span: Span,
) -> impl Iterator<Item = Import<'_>> {
    let mut nested = Vec::new();
    let leaf = match tree.kind {
        UseKind::Single(alias) => Some(ImportKind::Named(alias)),
        UseKind::Glob => Some(ImportKind::Glob),
        UseKind::Nested { items } => {
            for &(child, _, def_id) in items {
                collect_nested(child, def_id, tree.prefix.segments, &mut nested);
            }
            None
        },
    };
    leaf.map(|kind| Import {
        def_id,
        kind,
        span,
        prefix: tree.prefix,
        segments: Cow::Borrowed(tree.prefix.segments),
    })
    .into_iter()
    .chain(nested)
}

/// Keep a warning span for each glob and each group that contains a glob.
pub(super) fn collect_wildcard_spans(tree: UseTree<'_>, span: Span, spans: &mut Vec<Span>) {
    match tree.kind {
        UseKind::Single(_) => {},
        UseKind::Glob => spans.push(span),
        UseKind::Nested { items } => {
            let previous_count = spans.len();
            for &(child, _, _) in items {
                collect_wildcard_spans(child, child.prefix.span, spans);
            }
            if spans.len() > previous_count {
                spans.push(span);
            }
        },
    }
}

fn collect_nested<'hir>(
    tree: UseTree<'hir>,
    def_id: LocalDefId,
    parent_segments: &[PathSegment<'hir>],
    imports: &mut Vec<Import<'hir>>,
) {
    let mut segments = parent_segments.to_vec();
    segments.extend_from_slice(tree.prefix.segments);
    let kind = match tree.kind {
        UseKind::Single(alias) => {
            // `use parent::{self}` names the parent as if it were a single import.
            if let [.., parent, child] = segments.as_slice()
                && child.ident.name == SelfLower
            {
                let alias = if alias.name == SelfLower {
                    parent.ident
                } else {
                    alias
                };
                segments.pop();
                ImportKind::Named(alias)
            } else {
                ImportKind::Named(alias)
            }
        },
        UseKind::Glob => ImportKind::Glob,
        UseKind::Nested { items } => {
            for &(child, _, def_id) in items {
                collect_nested(child, def_id, &segments, imports);
            }
            return;
        },
    };
    imports.push(Import {
        def_id,
        kind,
        span: tree.prefix.span,
        prefix: tree.prefix,
        segments: Cow::Owned(segments),
    });
}
