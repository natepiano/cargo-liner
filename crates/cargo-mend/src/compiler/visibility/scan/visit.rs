use std::path::Path;

use anyhow::Result;
use rustc_hir::ForeignItem;
use rustc_hir::ImplItem;
use rustc_hir::Item;
use rustc_hir::ItemKind;
use rustc_middle::ty::TyCtxt;
use rustc_span::Span;

use super::FindingParams;
use super::ItemCategory;
use super::ItemInfo;
use super::VisibilityContext;
use super::pub_use_outside_subtree;
use super::record;
use crate::compiler::persistence::FindingsSink;
use crate::compiler::visibility::import;
use crate::compiler::visibility::import::ImportKind;
use crate::compiler::visibility::policy;
use crate::compiler::visibility::source;
use crate::compiler::visibility::source::DeclarationSpans;
use crate::compiler::visibility::source::VisibilityOrigin;
use crate::config::DiagnosticCode;
use crate::reporting::ExactBoundarySpelling;
use crate::reporting::FixSupport;
use crate::reporting::Severity;

pub(super) fn visit_item(
    visibility_context: &VisibilityContext<'_, '_>,
    item: &Item<'_>,
    findings_sink: &mut FindingsSink,
) -> Result<()> {
    match source::visibility_origin(
        visibility_context.tcx,
        item.owner_id.def_id,
        DeclarationSpans {
            declaration: item.span,
            visibility:  item.vis_span,
            name:        item.kind.ident().map(|ident| ident.span),
        },
    ) {
        VisibilityOrigin::Written => {},
        VisibilityOrigin::MacroMade => return Ok(()),
    }
    let Some(file_path) = source::real_file_path(visibility_context.tcx, item.vis_span) else {
        return Ok(());
    };
    let Some(visibility_text) = source::visibility_text(visibility_context.tcx, item.vis_span)?
    else {
        return Ok(());
    };

    if let ItemKind::Use(tree) = item.kind {
        let owner_module = visibility_context
            .tcx
            .parent_module_from_def_id(item.owner_id.def_id);
        if visibility_text == "pub"
            && policy::module_depth(visibility_context.tcx, owner_module.to_local_def_id()) <= 1
        {
            let mut spans = Vec::new();
            import::collect_wildcard_spans(tree, item.span, &mut spans);
            for span in spans {
                record_wildcard_parent_pub_use(
                    visibility_context.tcx,
                    &file_path,
                    span,
                    findings_sink,
                )?;
            }
        }
        for import in import::bindings(tree, item.owner_id.def_id, item.span) {
            let ident = match import.kind {
                ImportKind::Named(ident) => Some(ident),
                ImportKind::Glob => None,
            };
            pub_use_outside_subtree::record(
                visibility_context.tcx,
                item,
                &import,
                &file_path,
                visibility_context.root_module,
                findings_sink,
            )?;
            let name = ident.map(|ident| ident.to_string());
            record::record_visibility_findings(
                visibility_context,
                &ItemInfo {
                    def_id:          import.def_id,
                    file_path:       &file_path,
                    visibility_text: &visibility_text,
                    kind_label:      source::item_kind_label(item.kind),
                    name:            name.as_deref(),
                    highlight_span:  source::highlight_span(
                        item.vis_span,
                        ident.map(|ident| ident.span),
                    ),
                    category:        ItemCategory::Use,
                    facade_subject:  import.def_id,
                },
                findings_sink,
            )?;
        }
        return Ok(());
    }
    let name = item.kind.ident().as_ref().map(ToString::to_string);
    record::record_visibility_findings(
        visibility_context,
        &ItemInfo {
            def_id:          item.owner_id.def_id,
            file_path:       &file_path,
            visibility_text: &visibility_text,
            kind_label:      source::item_kind_label(item.kind),
            name:            name.as_deref(),
            highlight_span:  source::highlight_span(
                item.vis_span,
                item.kind.ident().map(|ident| ident.span),
            ),
            category:        match item.kind {
                ItemKind::Mod(..) => ItemCategory::Module,
                _ => ItemCategory::Declaration,
            },
            facade_subject:  item.owner_id.def_id,
        },
        findings_sink,
    )
}

fn record_wildcard_parent_pub_use(
    tcx: TyCtxt<'_>,
    file_path: &Path,
    span: Span,
    findings_sink: &mut FindingsSink,
) -> Result<()> {
    findings_sink.findings.push(source::build_finding(
        tcx,
        file_path,
        span,
        FindingParams {
            severity:                Severity::Warning,
            diagnostic_code:         DiagnosticCode::WildcardParentPubUse,
            item:                    None,
            message:                 String::new(),
            suggestion:              None,
            fix_support:             FixSupport::None,
            related:                 None,
            visibility_annotation:   None,
            item_def_path:           None,
            narrower_scope_def_path: None,
            exact_boundary_spelling: ExactBoundarySpelling::CratePath,
        },
    )?);
    Ok(())
}

pub(super) fn visit_impl_item(
    visibility_context: &VisibilityContext<'_, '_>,
    item: &ImplItem<'_>,
    findings_sink: &mut FindingsSink,
) -> Result<()> {
    let Some(visibility_span) = item.vis_span() else {
        return Ok(());
    };
    match source::visibility_origin(
        visibility_context.tcx,
        item.owner_id.def_id,
        DeclarationSpans {
            declaration: item.span,
            visibility:  visibility_span,
            name:        Some(item.ident.span),
        },
    ) {
        VisibilityOrigin::Written => {},
        VisibilityOrigin::MacroMade => return Ok(()),
    }
    let Some(file_path) = source::real_file_path(visibility_context.tcx, visibility_span) else {
        return Ok(());
    };
    let Some(visibility_text) = source::visibility_text(visibility_context.tcx, visibility_span)?
    else {
        return Ok(());
    };

    let name = item.ident.to_string();
    let facade_subject = visibility_context
        .reexport_index
        .facade_subject(item.owner_id.def_id);

    record::record_visibility_findings(
        visibility_context,
        &ItemInfo {
            def_id: item.owner_id.def_id,
            file_path: &file_path,
            visibility_text: &visibility_text,
            kind_label: Some(source::impl_item_kind_label(item.kind)),
            name: Some(name.as_str()),
            highlight_span: source::highlight_span(visibility_span, Some(item.ident.span)),
            category: ItemCategory::Declaration,
            facade_subject,
        },
        findings_sink,
    )
}

pub(super) fn visit_foreign_item(
    visibility_context: &VisibilityContext<'_, '_>,
    item: &ForeignItem<'_>,
    findings_sink: &mut FindingsSink,
) -> Result<()> {
    match source::visibility_origin(
        visibility_context.tcx,
        item.owner_id.def_id,
        DeclarationSpans {
            declaration: item.span,
            visibility:  item.vis_span,
            name:        Some(item.ident.span),
        },
    ) {
        VisibilityOrigin::Written => {},
        VisibilityOrigin::MacroMade => return Ok(()),
    }
    let Some(file_path) = source::real_file_path(visibility_context.tcx, item.vis_span) else {
        return Ok(());
    };
    let Some(visibility_text) = source::visibility_text(visibility_context.tcx, item.vis_span)?
    else {
        return Ok(());
    };

    let name = item.ident.to_string();

    record::record_visibility_findings(
        visibility_context,
        &ItemInfo {
            def_id:          item.owner_id.def_id,
            file_path:       &file_path,
            visibility_text: &visibility_text,
            kind_label:      Some(source::foreign_item_kind_label(item.kind)),
            name:            Some(name.as_str()),
            highlight_span:  source::highlight_span(item.vis_span, Some(item.ident.span)),
            category:        ItemCategory::Declaration,
            facade_subject:  item.owner_id.def_id,
        },
        findings_sink,
    )
}
