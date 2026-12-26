use std::collections::BTreeSet;
use std::mem;

use proc_macro2::LineColumn;
use syn::Block;
use syn::File;
use syn::ItemMod;
use syn::ItemUse;
use syn::Visibility;
use syn::spanned::Spanned;
use syn::visit::Visit;
use syn::visit::visit_block;
use syn::visit::visit_item_mod;

use super::support;
use super::support::CrateSources;
use super::support::FunctionDefinition;
use super::support::ImportNameCase;
use super::support::ModuleResolution;
use crate::fixes::imports::ConditionalAttributes;
use crate::fixes::imports::ImportSource;
use crate::fixes::imports::ScopeKind;
use crate::rust_syntax::PathAnchor;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ImportTarget {
    ParentModule,
    OtherModule,
}

pub(super) struct RawCandidate {
    pub(super) function_name:          String,
    pub(super) module_name:            String,
    pub(super) module_path:            String,
    pub(super) absolute_module:        Vec<String>,
    pub(super) replacement_use:        String,
    pub(super) conditional_attributes: ConditionalAttributes,
    pub(super) span_start:             LineColumn,
    pub(super) span_end:               LineColumn,
    /// True when the target module is the file's own parent module.
    /// The use statement should be deleted and references rewritten as `super::fn(...)`.
    pub(super) import_target:          ImportTarget,
    /// Inline `mod` chain containing the `use` — empty at file top level.
    /// An import inside `mod tests` binds nothing at file top level (and vice
    /// versa), so dedup and reuse decisions must compare scopes.
    pub(super) inline_scope:           Vec<String>,
}

pub(super) struct ImportDetector<'a> {
    pub(super) crate_sources:       CrateSources<'a>,
    pub(super) current_module_path: Vec<String>,
    pub(super) inline_scope:        Vec<String>,
    pub(super) declared_modules:    &'a BTreeSet<String>,
    pub(super) candidates:          Vec<RawCandidate>,
}

/// Function-import analysis borrowing the file scan's checked index.
struct FunctionImportVisitor<'visit, 'source> {
    detector:   &'visit mut ImportDetector<'source>,
    source:     &'visit ImportSource<'source>,
    /// The kind of the scope that holds the visited `use` item.
    scope_kind: ScopeKind,
}

impl<'source> ImportDetector<'source> {
    pub(super) fn visit_file(&mut self, node: &File, source: &ImportSource<'source>) {
        FunctionImportVisitor {
            detector: self,
            source,
            scope_kind: ScopeKind::Module,
        }
        .visit_file(node);
    }
}

impl Visit<'_> for FunctionImportVisitor<'_, '_> {
    fn visit_item_use(&mut self, node: &ItemUse) {
        if let Some(candidate) = analyze_function_import(
            self.detector.crate_sources,
            self.source,
            &self.detector.current_module_path,
            &self.detector.inline_scope,
            self.detector.declared_modules,
            self.scope_kind,
            node,
        ) {
            self.detector.candidates.push(candidate);
        }
    }

    fn visit_block(&mut self, node: &Block) {
        let outer_scope_kind = mem::replace(&mut self.scope_kind, ScopeKind::Block);
        visit_block(self, node);
        self.scope_kind = outer_scope_kind;
    }

    fn visit_item_mod(&mut self, node: &ItemMod) {
        if node.content.is_some() {
            let outer_scope_kind = mem::replace(&mut self.scope_kind, ScopeKind::Module);
            self.detector
                .current_module_path
                .push(node.ident.to_string());
            self.detector.inline_scope.push(node.ident.to_string());
            visit_item_mod(self, node);
            self.detector.inline_scope.pop();
            self.detector.current_module_path.pop();
            self.scope_kind = outer_scope_kind;
        } else {
            visit_item_mod(self, node);
        }
    }
}

fn analyze_function_import(
    crate_sources: CrateSources<'_>,
    source: &ImportSource<'_>,
    current_module_path: &[String],
    inline_scope: &[String],
    declared_modules: &BTreeSet<String>,
    scope_kind: ScopeKind,
    node: &ItemUse,
) -> Option<RawCandidate> {
    // `analyze_function_import` rejects `node.vis` other than `Visibility::Inherited`: a `use` with
    // visibility is a re-export, and other modules call the function
    // as `this_module::function`. Rewriting it to re-export the module would
    // change that path (and fail outright when the module is private).
    if !matches!(node.vis, Visibility::Inherited) {
        return None;
    }

    let flat = support::flatten_use_tree(&node.tree)?;

    if flat.rename.is_some() {
        return None;
    }

    let path_anchor = PathAnchor::first(&flat.prefix)?;
    match path_anchor {
        PathAnchor::Crate | PathAnchor::Super => {},
        PathAnchor::SelfMod | PathAnchor::SelfType | PathAnchor::Name => return None,
    }

    if flat.prefix.len() < 2 {
        return None;
    }

    let leaf = &flat.leaf;
    match support::import_name_case(leaf) {
        ImportNameCase::SnakeCase => {},
        ImportNameCase::NotSnakeCase => return None,
    }

    let absolute_module = support::resolve_to_absolute(&flat.prefix, current_module_path)?;
    let mut absolute_segments = absolute_module.clone();
    absolute_segments.push(leaf.clone());
    match support::module_resolution(crate_sources, &absolute_segments) {
        ModuleResolution::Module => return None,
        ModuleResolution::NotModule => {},
    }
    match support::function_definition(crate_sources, &absolute_module, leaf) {
        FunctionDefinition::Defined => {},
        FunctionDefinition::NotDefined => return None,
    }

    let module_segments = &flat.prefix;
    let module_name = module_segments.last()?.clone();
    match PathAnchor::from(module_name.as_str()) {
        PathAnchor::Crate | PathAnchor::Super => return None,
        PathAnchor::SelfMod | PathAnchor::SelfType | PathAnchor::Name => {},
    }
    match support::import_name_case(&module_name) {
        ImportNameCase::SnakeCase => {},
        ImportNameCase::NotSnakeCase => return None,
    }
    if declared_modules.contains(&module_name) {
        return None;
    }

    let shortened_module_segments =
        support::shorten_module_path(current_module_path, module_segments);
    // In a `ScopeKind::Block`, a different binding of the block can hide the first name of a
    // child path. `module_segments` starts with `crate` or `super`, which no binding hides.
    let shortened_module_segments =
        match (scope_kind, PathAnchor::first(&shortened_module_segments)) {
            (ScopeKind::Block, Some(PathAnchor::Name)) => module_segments.clone(),
            _ => shortened_module_segments,
        };
    let import_target = match shortened_module_segments.as_slice() {
        [segment] if PathAnchor::from(segment.as_str()) == PathAnchor::Super => {
            ImportTarget::ParentModule
        },
        _ => ImportTarget::OtherModule,
    };
    let module_path = shortened_module_segments.join("::");
    let replacement_use = if import_target == ImportTarget::ParentModule {
        String::new()
    } else {
        format!("use {module_path};")
    };
    let span = node.span();
    let conditional_attributes = ConditionalAttributes::from_attributes(source, &node.attrs);

    Some(RawCandidate {
        function_name: leaf.clone(),
        module_name,
        module_path,
        absolute_module,
        replacement_use,
        conditional_attributes,
        span_start: span.start(),
        span_end: span.end(),
        import_target,
        inline_scope: inline_scope.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn function_analysis_uses_the_required_leaf_and_module_prefix() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(
            dir.path().join("lib.rs"),
            "mod util {
                pub fn run() {}
                macro_rules! accessor { ($name:ident) => { pub trait $name {} }; }
                accessor!(client_version);
                pub use inner::step;
                mod inner { pub fn step() {} }
            }",
        )?;
        let sources = crate::rust_syntax::ParsedSources::default();
        let crate_sources = super::CrateSources {
            source_root: dir.path(),
            sources:     &sources,
        };
        let text = "use crate::util::run;";
        let source = super::ImportSource::new(text);
        let node = syn::parse_str(text)?;
        let candidate = super::analyze_function_import(
            crate_sources,
            &source,
            &[],
            &[],
            &std::collections::BTreeSet::new(),
            super::ScopeKind::Module,
            &node,
        )
        .ok_or_else(|| anyhow::anyhow!("expected a function import"))?;
        assert_eq!(candidate.function_name, "run");
        assert_eq!(candidate.module_name, "util");
        assert_eq!(candidate.absolute_module, ["util"]);
        assert_eq!(candidate.replacement_use, "use crate::util;");
        let text = "use crate::util::step;";
        assert!(
            super::analyze_function_import(
                crate_sources,
                &super::ImportSource::new(text),
                &[],
                &[],
                &std::collections::BTreeSet::new(),
                super::ScopeKind::Module,
                &syn::parse_str(text)?,
            )
            .is_some(),
            "a function re-exported by the module stays a function import"
        );
        for text in [
            "use run;",
            "use crate::run;",
            "use crate::util::run as execute;",
            "use crate::util::client_version;",
        ] {
            let source = super::ImportSource::new(text);
            assert!(
                super::analyze_function_import(
                    crate_sources,
                    &source,
                    &[],
                    &[],
                    &std::collections::BTreeSet::new(),
                    super::ScopeKind::Module,
                    &syn::parse_str(text)?,
                )
                .is_none()
            );
        }
        Ok(())
    }
}
