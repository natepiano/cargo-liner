use std::collections::BTreeMap;
use std::collections::BTreeSet;

use anyhow::Result;
use proc_macro2::LineColumn;
use proc_macro2::Span;
use syn::Arm;
use syn::Block;
use syn::Expr;
use syn::ExprClosure;
use syn::ExprForLoop;
use syn::ExprIf;
use syn::ExprWhile;
use syn::FieldValue;
use syn::File;
use syn::FnArg;
use syn::GenericParam;
use syn::Generics;
use syn::ImplItem;
use syn::ImplItemFn;
use syn::Item;
use syn::ItemFn;
use syn::ItemForeignMod;
use syn::ItemMod;
use syn::ItemUse;
use syn::Local;
use syn::Macro;
use syn::Member;
use syn::Pat;
use syn::PatGuard;
use syn::Path;
use syn::Signature;
use syn::Stmt;
use syn::TraitItem;
use syn::TraitItemFn;
use syn::spanned::Spanned;
use syn::visit;
use syn::visit::Visit;

use super::bare_reference;
use super::bare_reference::BareReference;
use super::item_search;
use super::name_lookup::LexicalScope;
use super::name_lookup::LexicalScopes;
use super::name_lookup::NameBinding;
use super::name_lookup::Namespace;
use super::name_lookup::ResolvedName;
use super::name_lookup::UnfollowedGlob;
use super::preserved_imports;
use super::support;
use super::support::CrateSources;
use super::support::FunctionDefinition;
use super::support::ModuleResolution;
use super::support::SourceSpan;
use crate::fixes::imports;
use crate::fixes::imports::ConditionalAttributes;
use crate::fixes::imports::ImportSource;
use crate::fixes::imports::ScopeKind;
use crate::fixes::imports::UseBinding;
use crate::rust_syntax;
use crate::rust_syntax::PathAnchor;

/// A `BareReference` and the one function import that it names in every build.
pub(super) struct ImportReference {
    /// The start of the `use` item, equal to `RawCandidate::span_start` for a candidate.
    pub(super) import_start:   LineColumn,
    pub(super) bare_reference: BareReference,
}

/// The names that the rewrite of a file changes and writes.
pub(super) struct ImportedNames {
    pub(super) functions:       BTreeSet<String>,
    /// The crate path of the module that the rewrite of an import names, by the start of the `use`
    /// item. A rewrite to `super::` writes no module name.
    pub(super) written_modules: BTreeMap<LineColumn, Vec<String>>,
    /// The crate path of the module of each call that the rewrite can shorten to
    /// `module::function`. The key is the start of the path.
    pub(super) inline_calls:    BTreeMap<LineColumn, Vec<String>>,
}

impl ImportedNames {
    fn contains(&self, name: &str) -> bool {
        self.functions.contains(name)
            || self
                .written_modules
                .values()
                .chain(self.inline_calls.values())
                .filter_map(|module_path| module_path.last())
                .any(|module_name| module_name == name)
    }
}

enum GlobTarget {
    /// The inline `mod` nesting depth of an enclosing module. Depth 0 is the file scope.
    EnclosingModule(usize),
    /// A path of one name, as in `use Choice::*`.
    Name(String),
    Other,
}

pub(super) struct ReferenceCollector<'a> {
    source:                       &'a ImportSource<'a>,
    crate_sources:                CrateSources<'a>,
    current_module_path:          &'a [String],
    imported_names:               &'a ImportedNames,
    pub(super) references:        Result<Vec<ImportReference>>,
    /// The function names whose imports and calls all stay.
    pub(super) preserved_imports: BTreeSet<String>,
    /// The starts of the `use` items that stay with their calls. The module name of the rewrite
    /// can name a different module at the import or at one of its calls. The new import can also
    /// hide a value of that name.
    pub(super) kept_imports:      BTreeSet<LineColumn>,
    /// The starts of the `ImportedNames::inline_calls` whose module name reaches their module. A
    /// call that this visitor does not see is not here, so it keeps its full path.
    pub(super) short_calls:       BTreeSet<LineColumn>,
    /// The modules of `ImportedNames::inline_calls` that the file scope can import.
    importable_modules:           BTreeSet<Vec<String>>,
    scopes:                       LexicalScopes,
    inline_modules:               Vec<String>,
}

impl<'a> ReferenceCollector<'a> {
    pub(super) const fn new(
        source: &'a ImportSource<'a>,
        crate_sources: CrateSources<'a>,
        current_module_path: &'a [String],
        imported_names: &'a ImportedNames,
    ) -> Self {
        Self {
            source,
            crate_sources,
            current_module_path,
            imported_names,
            references: Ok(Vec::new()),
            preserved_imports: BTreeSet::new(),
            kept_imports: BTreeSet::new(),
            short_calls: BTreeSet::new(),
            importable_modules: BTreeSet::new(),
            scopes: LexicalScopes::new(),
            inline_modules: Vec::new(),
        }
    }

    /// The start of the function import that `name` uses here, when `name` is one of
    /// `imported_names`. A name that the rewrite cannot qualify goes to `preserved_imports`, and
    /// `scan_file` then drops each candidate of that name, so the imports and the calls stay. An
    /// import whose module name is wrong here goes to `kept_imports`, and `scan_file` drops only
    /// its candidate.
    fn import_start(&mut self, name: &str) -> Option<LineColumn> {
        if !self.imported_names.functions.contains(name) {
            return None;
        }
        match self
            .scopes
            .resolve(name, &self.imported_names.written_modules)
        {
            ResolvedName::Import(start) => Some(start),
            ResolvedName::KeptImport(start) => {
                self.kept_imports.insert(start);
                None
            },
            ResolvedName::PreservedName => {
                self.preserved_imports.insert(name.to_owned());
                None
            },
            ResolvedName::NoImport => None,
        }
    }

    fn module_path(&self) -> Vec<String> {
        [self.current_module_path, self.inline_modules.as_slice()].concat()
    }

    /// The scope that `items` make, and the names of `GlobTarget::Name` in it. Declarations are
    /// in scope throughout the whole module or block no matter where they sit in it, so callers
    /// enter this scope before they visit its contents.
    fn item_scope<'item>(
        &self,
        kind: ScopeKind,
        items: impl IntoIterator<Item = &'item Item>,
    ) -> (LexicalScope, Vec<String>) {
        let mut scope = LexicalScope::new(kind);
        let mut glob_names = Vec::new();
        for item in items {
            let gates =
                ConditionalAttributes::from_attributes(self.source, imports::item_attributes(item));
            let Item::Use(item_use) = item else {
                self.declare_item(&mut scope, kind, item, &gates);
                continue;
            };
            for use_binding in imports::collect_use_bindings(&item_use.tree) {
                match use_binding {
                    UseBinding::Named { name, path } => {
                        let start = item_use.span().start();
                        self.declare_import(&mut scope, name, &path, start, &gates);
                    },
                    UseBinding::Glob { path } => match self.glob_target(kind, &path) {
                        GlobTarget::EnclosingModule(depth) => {
                            scope.enclosing_module_globs.push(depth);
                        },
                        GlobTarget::Name(name) => glob_names.push(name),
                        GlobTarget::Other => scope.unfollowed_glob = UnfollowedGlob::Present,
                    },
                }
            }
        }
        (scope, glob_names)
    }

    /// Whether `name` is an enum of this file at the visited node, and a glob of that enum
    /// brings in none of `imported_names`.
    fn is_enum_glob(&self, name: &str) -> bool {
        let bindings = self.scopes.lookup(name, Namespace::Type);
        !bindings.is_empty()
            && bindings.iter().all(|binding| {
                matches!(
                    binding,
                    NameBinding::Enum(variants)
                        if !variants
                            .iter()
                            .any(|variant| self.imported_names.contains(variant))
                )
            })
    }

    /// Sets `unfollowed_glob` of the active scope when one of `glob_names` is not a glob of an
    /// enum. The enum can be in this scope or in an outer scope, so callers enter the scope first.
    fn record_glob_names(&mut self, glob_names: &[String]) {
        if glob_names.iter().any(|name| !self.is_enum_glob(name)) {
            self.scopes.active_scope.unfollowed_glob = UnfollowedGlob::Present;
        }
    }

    /// Declares the names that `item` binds in its module or block. A `macro_rules!` name is in
    /// a different namespace. `Item` is `#[non_exhaustive]`; a variant syn adds later declares no
    /// name here, which at worst rewrites a reference this collector should have left alone.
    fn declare_item(
        &self,
        scope: &mut LexicalScope,
        kind: ScopeKind,
        item: &Item,
        gates: &ConditionalAttributes,
    ) {
        if let Some(ident) = item_search::value_ident(item) {
            scope.declare(ident.to_string(), NameBinding::Local, gates);
        }
        let (ident, binding) = match item {
            Item::Enum(item_enum) => {
                let variants = item_enum
                    .variants
                    .iter()
                    .map(|variant| variant.ident.to_string())
                    .collect();
                (&item_enum.ident, NameBinding::Enum(variants))
            },
            Item::ExternCrate(item_extern_crate) => {
                let ident = item_extern_crate
                    .rename
                    .as_ref()
                    .map_or(&item_extern_crate.ident, |(_, rename)| rename);
                (ident, NameBinding::Type)
            },
            Item::ForeignMod(foreign_mod) => {
                self.declare_foreign_items(scope, foreign_mod, gates);
                return;
            },
            Item::Mod(item_mod) => {
                let binding = match kind {
                    ScopeKind::Module => {
                        let mut module_path = self.module_path();
                        module_path.push(item_mod.ident.to_string());
                        NameBinding::Module(module_path)
                    },
                    // No crate path names a module that a block declares.
                    ScopeKind::Block => NameBinding::Type,
                };
                (&item_mod.ident, binding)
            },
            Item::Struct(item_struct) => (&item_struct.ident, NameBinding::Type),
            Item::Trait(item_trait) => (&item_trait.ident, NameBinding::Type),
            Item::TraitAlias(item_trait_alias) => (&item_trait_alias.ident, NameBinding::Type),
            Item::Type(item_type) => (&item_type.ident, NameBinding::Type),
            Item::Union(item_union) => (&item_union.ident, NameBinding::Type),
            _ => return,
        };
        scope.declare(ident.to_string(), binding, gates);
    }

    /// Declares the functions and statics of an `extern` block.
    fn declare_foreign_items(
        &self,
        scope: &mut LexicalScope,
        foreign_mod: &ItemForeignMod,
        block_gates: &ConditionalAttributes,
    ) {
        for foreign_item in &foreign_mod.items {
            let Some(ident) = item_search::foreign_value_ident(foreign_item) else {
                continue;
            };
            let mut gates = block_gates.clone();
            gates.extend(ConditionalAttributes::from_attributes(
                self.source,
                imports::foreign_item_attributes(foreign_item),
            ));
            scope.declare(ident.to_string(), NameBinding::Local, &gates);
        }
    }

    /// Declares what one import binds. One path can name a function and a module. A name that is
    /// not one of `imported_names` stays `NameBinding::Unresolved`, because only
    /// `is_enum_glob` looks it up.
    fn declare_import(
        &self,
        scope: &mut LexicalScope,
        name: String,
        path: &str,
        start: LineColumn,
        gates: &ConditionalAttributes,
    ) {
        if !self.imported_names.contains(&name) {
            scope.declare(name, NameBinding::Unresolved, gates);
            return;
        }
        let segments = imports::path_segments(path);
        let Some(absolute_path) = support::resolve_to_absolute(
            rust_syntax::trim_leading_self(&segments),
            &self.module_path(),
        ) else {
            scope.declare(name, NameBinding::Unresolved, gates);
            return;
        };
        let mut function_definition = FunctionDefinition::NotDefined;
        if let Some((leaf, module_path)) = absolute_path.split_last() {
            function_definition =
                support::function_definition(self.crate_sources, module_path, leaf);
            if function_definition == FunctionDefinition::Defined {
                if let Some(written_module) = self.imported_names.written_modules.get(&start)
                    && let Some(module_name) = written_module.last()
                {
                    scope.declare(
                        module_name.clone(),
                        NameBinding::WrittenModule(written_module.clone()),
                        gates,
                    );
                }
                scope.declare(name.clone(), NameBinding::FunctionImport(start), gates);
            }
        }
        match (
            support::module_resolution(self.crate_sources, &absolute_path),
            function_definition,
        ) {
            (ModuleResolution::Module, _) => {
                scope.declare(name, NameBinding::Module(absolute_path), gates);
            },
            (ModuleResolution::NotModule, FunctionDefinition::NotDefined) => {
                scope.declare(name, NameBinding::Unresolved, gates);
            },
            (ModuleResolution::NotModule, FunctionDefinition::Defined) => {},
        }
    }

    /// What a glob in a scope of `kind` names.
    fn glob_target(&self, kind: ScopeKind, glob_path: &str) -> GlobTarget {
        let module_path = self.module_path();
        let segments = imports::path_segments(glob_path);
        let module_segments = rust_syntax::trim_leading_self(&segments);
        let target = if module_segments.is_empty() {
            Some(module_path.clone())
        } else {
            support::resolve_to_absolute(module_segments, &module_path)
        };
        if let Some(target) = target
            && module_path.starts_with(&target)
            && (target.len() < module_path.len() || kind == ScopeKind::Block)
            && let Some(depth) = target.len().checked_sub(self.current_module_path.len())
        {
            return GlobTarget::EnclosingModule(depth);
        }
        match segments.as_slice() {
            [name] if PathAnchor::from(name.as_str()) == PathAnchor::Name => {
                GlobTarget::Name(name.clone())
            },
            _ => GlobTarget::Other,
        }
    }

    /// Whether the scope at the visited node can import the module at `module_path`. The import
    /// also binds each value with the module name that the parent module supplies. Such a value
    /// can hide a value that this scope sees. `own_import` is the start of the import that the
    /// rewrite replaces.
    fn can_import_module(&self, module_path: &[String], own_import: Option<LineColumn>) -> bool {
        module_path
            .split_last()
            .is_some_and(|(module_name, parent)| {
                self.scopes.reaches_module(module_path)
                    && (!self.scopes.binds_value(module_name, own_import)
                        || !item_search::can_supply_value(
                            self.crate_sources,
                            parent,
                            module_name,
                            &self.module_path(),
                        ))
            })
    }

    fn record_reference(&mut self, name: String, import_start: LineColumn, span: Span) {
        match SourceSpan::new(self.source, span.start(), span.end()) {
            Ok(location) => {
                if let Ok(references) = &mut self.references {
                    references.push(ImportReference {
                        import_start,
                        bare_reference: BareReference {
                            name,
                            byte_start: location.start().byte(),
                            byte_end: location.end(),
                            inline_mod_depth: self.inline_modules.len(),
                        },
                    });
                }
            },
            Err(error) => self.references = Err(error),
        }
    }

    /// Enters a scope with the names that `generics` binds. A const parameter is a value, and a
    /// type parameter can hide a module.
    fn enter_generics(&mut self, generics: &Generics) {
        let mut scope = LexicalScope::new(ScopeKind::Block);
        for generic_param in &generics.params {
            match generic_param {
                GenericParam::Const(const_param) => scope.bind_variables(
                    BTreeSet::from([const_param.ident.to_string()]),
                    &ConditionalAttributes::from_attributes(self.source, &const_param.attrs),
                ),
                GenericParam::Type(type_param) => scope.declare(
                    type_param.ident.to_string(),
                    NameBinding::Type,
                    &ConditionalAttributes::from_attributes(self.source, &type_param.attrs),
                ),
                GenericParam::Lifetime(_) => {},
            }
        }
        self.scopes.enter(scope);
    }

    /// The parameters are in scope only in `body`, so `visit_function` visits the
    /// signature first.
    fn visit_function(&mut self, signature: &Signature, body: &Block) {
        self.visit_signature(signature);
        let mut params = BTreeSet::new();
        collect_fn_param_bindings(signature.inputs.iter(), &mut params);
        self.scopes.enter_with(params);
        self.visit_block(body);
        self.scopes.exit();
    }

    /// Records a function name that uses an import, or a call with a full path that the rewrite can
    /// shorten.
    fn record_function_path(&mut self, path: &Path) {
        let path_segment = &path.segments[0];
        if path.segments.len() == 1 {
            let name = path_segment.ident.to_string();
            if let Some(import_start) = self.import_start(&name) {
                self.record_reference(name, import_start, path_segment.ident.span());
            }
            return;
        }
        let start = path_segment.ident.span().start();
        if self
            .imported_names
            .inline_calls
            .get(&start)
            .is_some_and(|module_path| {
                self.importable_modules.contains(module_path)
                    && self.scopes.reaches_module(module_path)
            })
        {
            self.short_calls.insert(start);
        }
    }

    /// A successful let-chain operand binds names for the operands to its
    /// right and the conditional body. Its initializer still sees the outer
    /// bindings. Both `if` and `while` use this traversal in a temporary scope.
    fn visit_condition(&mut self, condition: &Expr) {
        match condition {
            Expr::Let(binding) => {
                for attr in &binding.attrs {
                    self.visit_attribute(attr);
                }
                self.visit_pat(&binding.pat);
                self.visit_expr(&binding.expr);
                let mut bindings = BTreeSet::new();
                collect_pat_bindings(&binding.pat, &mut bindings);
                self.scopes
                    .active_scope
                    .bind_variables(bindings, &ConditionalAttributes::default());
            },
            Expr::Binary(binary) if matches!(binary.op, syn::BinOp::And(_)) => {
                for attr in &binary.attrs {
                    self.visit_attribute(attr);
                }
                self.visit_condition(&binary.left);
                self.visit_condition(&binary.right);
            },
            _ => self.visit_expr(condition),
        }
    }
}

impl Visit<'_> for ReferenceCollector<'_> {
    fn visit_file(&mut self, node: &File) {
        self.preserved_imports = preserved_imports::collect(node);
        let (scope, glob_names) = self.item_scope(ScopeKind::Module, &node.items);
        self.scopes.active_scope = scope;
        self.record_glob_names(&glob_names);
        self.importable_modules = self
            .imported_names
            .inline_calls
            .values()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|module_path| self.can_import_module(module_path, None))
            .cloned()
            .collect();
        visit::visit_file(self, node);
    }

    /// An item in a block does not see the variables of the functions that enclose it. A
    /// `macro_rules!` body does. A `use` item in the block can hide them, so `visit_item_use` also
    /// needs them.
    fn visit_item(&mut self, item: &Item) {
        if matches!(item, Item::Macro(_) | Item::Use(_)) {
            visit::visit_item(self, item);
            return;
        }
        let hidden_variables = self.scopes.take_variables();
        if let Some(generics) = item_generics(item) {
            self.enter_generics(generics);
            visit::visit_item(self, item);
            self.scopes.exit();
        } else {
            visit::visit_item(self, item);
        }
        self.scopes.restore_variables(hidden_variables);
    }

    fn visit_impl_item(&mut self, impl_item: &ImplItem) {
        let generics = match impl_item {
            ImplItem::Const(impl_item_const) => &impl_item_const.generics,
            ImplItem::Fn(impl_item_fn) => &impl_item_fn.sig.generics,
            ImplItem::Type(impl_item_type) => &impl_item_type.generics,
            _ => {
                visit::visit_impl_item(self, impl_item);
                return;
            },
        };
        self.enter_generics(generics);
        visit::visit_impl_item(self, impl_item);
        self.scopes.exit();
    }

    fn visit_trait_item(&mut self, trait_item: &TraitItem) {
        let generics = match trait_item {
            TraitItem::Const(trait_item_const) => &trait_item_const.generics,
            TraitItem::Fn(trait_item_fn) => &trait_item_fn.sig.generics,
            TraitItem::Type(trait_item_type) => &trait_item_type.generics,
            _ => {
                visit::visit_trait_item(self, trait_item);
                return;
            },
        };
        self.enter_generics(generics);
        visit::visit_trait_item(self, trait_item);
        self.scopes.exit();
    }

    /// The rewrite of an import binds its module name also when no call uses the import. The import
    /// stays when that name can hide a different module or value.
    fn visit_item_use(&mut self, item_use: &ItemUse) {
        let start = item_use.span().start();
        if self
            .imported_names
            .written_modules
            .get(&start)
            .is_some_and(|module_path| !self.can_import_module(module_path, Some(start)))
        {
            self.kept_imports.insert(start);
        }
    }

    fn visit_item_mod(&mut self, item_mod: &ItemMod) {
        let Some((_, items)) = &item_mod.content else {
            visit::visit_item_mod(self, item_mod);
            return;
        };
        // `ReferenceCollector::visit_item_mod` calls `item_scope` because an inline `mod` does
        // not inherit the file's imports: a bare name inside it resolves to the module's
        // own items and `use` bindings. `#[cfg(test)] mod tests { fn reconcile(..) {..} }`
        // next to a file-scope `use crate::reconcile::reconcile;` is the case that
        // matters — rewriting the call to `reconcile::reconcile()` resolves
        // to the local fn, not a module (E0433).
        self.inline_modules.push(item_mod.ident.to_string());
        let (scope, glob_names) = self.item_scope(ScopeKind::Module, items);
        self.scopes.enter(scope);
        self.record_glob_names(&glob_names);
        visit::visit_item_mod(self, item_mod);
        self.scopes.exit();
        self.inline_modules.pop();
    }

    fn visit_block(&mut self, block: &Block) {
        let items = block.stmts.iter().filter_map(|statement| match statement {
            Stmt::Item(item) => Some(item),
            _ => None,
        });
        let (scope, glob_names) = self.item_scope(ScopeKind::Block, items);
        self.scopes.enter(scope);
        self.record_glob_names(&glob_names);
        visit::visit_block(self, block);
        self.scopes.exit();
    }

    fn visit_local(&mut self, local: &Local) {
        for attribute in &local.attrs {
            self.visit_attribute(attribute);
        }
        self.visit_pat(&local.pat);
        if let Some(local_init) = &local.init {
            self.visit_expr(&local_init.expr);
            if let Some((_, diverge)) = &local_init.diverge {
                self.visit_expr(diverge);
            }
        }
        let mut bindings = BTreeSet::new();
        collect_pat_bindings(&local.pat, &mut bindings);
        let gates = ConditionalAttributes::from_attributes(self.source, &local.attrs);
        self.scopes.active_scope.bind_variables(bindings, &gates);
    }

    fn visit_item_fn(&mut self, item_fn: &ItemFn) {
        for attribute in &item_fn.attrs {
            self.visit_attribute(attribute);
        }
        self.visit_function(&item_fn.sig, &item_fn.block);
    }

    fn visit_impl_item_fn(&mut self, impl_item_fn: &ImplItemFn) {
        for attribute in &impl_item_fn.attrs {
            self.visit_attribute(attribute);
        }
        self.visit_function(&impl_item_fn.sig, &impl_item_fn.block);
    }

    fn visit_trait_item_fn(&mut self, trait_item_fn: &TraitItemFn) {
        for attribute in &trait_item_fn.attrs {
            self.visit_attribute(attribute);
        }
        if let Some(body) = &trait_item_fn.default {
            self.visit_function(&trait_item_fn.sig, body);
        } else {
            self.visit_signature(&trait_item_fn.sig);
        }
    }

    fn visit_expr_closure(&mut self, expr_closure: &ExprClosure) {
        for attribute in &expr_closure.attrs {
            self.visit_attribute(attribute);
        }
        let mut params = BTreeSet::new();
        for input in &expr_closure.inputs {
            self.visit_pat(input);
            collect_pat_bindings(input, &mut params);
        }
        self.visit_return_type(&expr_closure.output);
        self.scopes.enter_with(params);
        self.visit_expr(&expr_closure.body);
        self.scopes.exit();
    }

    fn visit_expr_for_loop(&mut self, expr_for_loop: &ExprForLoop) {
        for attribute in &expr_for_loop.attrs {
            self.visit_attribute(attribute);
        }
        if let Some(label) = &expr_for_loop.label {
            self.visit_label(label);
        }
        self.visit_pat(&expr_for_loop.pat);
        self.visit_expr(&expr_for_loop.expr);
        let mut bindings = BTreeSet::new();
        collect_pat_bindings(&expr_for_loop.pat, &mut bindings);
        self.scopes.enter_with(bindings);
        self.visit_block(&expr_for_loop.body);
        self.scopes.exit();
    }

    fn visit_expr_if(&mut self, conditional: &ExprIf) {
        for attr in &conditional.attrs {
            self.visit_attribute(attr);
        }
        self.scopes.enter_with(BTreeSet::new());
        self.visit_condition(&conditional.cond);
        self.visit_block(&conditional.then_branch);
        self.scopes.exit();
        if let Some((_, branch)) = &conditional.else_branch {
            self.visit_expr(branch);
        }
    }

    fn visit_expr_while(&mut self, conditional: &ExprWhile) {
        for attr in &conditional.attrs {
            self.visit_attribute(attr);
        }
        if let Some(label) = &conditional.label {
            self.visit_label(label);
        }
        self.scopes.enter_with(BTreeSet::new());
        self.visit_condition(&conditional.cond);
        self.visit_block(&conditional.body);
        self.scopes.exit();
    }

    /// The names of the pattern and of each `let` in the guard are in scope in the body.
    fn visit_arm(&mut self, arm: &Arm) {
        for attribute in &arm.attrs {
            self.visit_attribute(attribute);
        }
        let (pat, guard) = match &arm.pat {
            Pat::Guard(pat_guard) => {
                for attribute in &pat_guard.attrs {
                    self.visit_attribute(attribute);
                }
                (pat_guard.pat.as_ref(), Some(pat_guard.guard.as_ref()))
            },
            pat => (pat, None),
        };
        self.visit_pat(pat);
        let mut bindings = BTreeSet::new();
        collect_pat_bindings(pat, &mut bindings);
        self.scopes.enter_with(bindings);
        if let Some(guard) = guard {
            self.visit_condition(guard);
        }
        self.visit_expr(&arm.body);
        self.scopes.exit();
    }

    /// The guard sees the names that its pattern binds. `visit_arm` reads the guard of a whole arm.
    fn visit_pat_guard(&mut self, pat_guard: &PatGuard) {
        for attribute in &pat_guard.attrs {
            self.visit_attribute(attribute);
        }
        self.visit_pat(&pat_guard.pat);
        let mut bindings = BTreeSet::new();
        collect_pat_bindings(&pat_guard.pat, &mut bindings);
        self.scopes.enter_with(bindings);
        self.visit_condition(&pat_guard.guard);
        self.scopes.exit();
    }

    fn visit_field_value(&mut self, field_value: &FieldValue) {
        for attribute in &field_value.attrs {
            self.visit_attribute(attribute);
        }
        if field_value.colon_token.is_none() {
            // Struct literal field shorthand `Foo { name }`. A path such as
            // `module::name` is not valid there, so the rewrite cannot qualify it.
            // A local binding needs no import. With no local binding, the name
            // comes from the import, so keep the import.
            if let Member::Named(name) = &field_value.member {
                let name = name.to_string();
                if self.import_start(&name).is_some() {
                    self.preserved_imports.insert(name);
                }
            }
            return;
        }
        self.visit_expr(&field_value.expr);
    }

    fn visit_expr(&mut self, node: &Expr) {
        match node {
            Expr::Path(expr_path) => {
                if expr_path.qself.is_none() {
                    self.record_function_path(&expr_path.path);
                }
                // The generic arguments and the `qself` type can hold calls.
                visit::visit_expr_path(self, expr_path);
            },
            _ => visit::visit_expr(self, node),
        }
    }

    fn visit_macro(&mut self, node: &Macro) {
        // `collect_bare_refs_from_tokens` sees identifiers, not scopes, so `import_start` finds
        // the import of each hit in the scopes of the macro call site.
        let mut bare_references = Vec::new();
        let result = bare_reference::collect_bare_refs_from_tokens(
            &node.tokens,
            self.source,
            &self.imported_names.functions,
            self.inline_modules.len(),
            &mut bare_references,
        );
        match result {
            Ok(()) => {
                let import_references: Vec<ImportReference> = bare_references
                    .into_iter()
                    .filter_map(|bare_reference| {
                        Some(ImportReference {
                            import_start: self.import_start(&bare_reference.name)?,
                            bare_reference,
                        })
                    })
                    .collect();
                if let Ok(references) = &mut self.references {
                    references.extend(import_references);
                }
            },
            Err(error) => self.references = Err(error),
        }
        visit::visit_macro(self, node);
    }
}

const fn item_generics(item: &Item) -> Option<&Generics> {
    match item {
        Item::Const(item_const) => Some(&item_const.generics),
        Item::Enum(item_enum) => Some(&item_enum.generics),
        Item::Fn(item_fn) => Some(&item_fn.sig.generics),
        Item::Impl(item_impl) => Some(&item_impl.generics),
        Item::Struct(item_struct) => Some(&item_struct.generics),
        Item::Trait(item_trait) => Some(&item_trait.generics),
        Item::TraitAlias(item_trait_alias) => Some(&item_trait_alias.generics),
        Item::Type(item_type) => Some(&item_type.generics),
        Item::Union(item_union) => Some(&item_union.generics),
        _ => None,
    }
}

fn collect_pat_bindings(pat: &Pat, bindings: &mut BTreeSet<String>) {
    match pat {
        Pat::Ident(pat_ident) => {
            bindings.insert(pat_ident.ident.to_string());
            if let Some((_, sub)) = &pat_ident.subpat {
                collect_pat_bindings(sub, bindings);
            }
        },
        Pat::Guard(pat_guard) => collect_pat_bindings(&pat_guard.pat, bindings),
        Pat::Tuple(pat_tuple) => {
            for elem in &pat_tuple.elems {
                collect_pat_bindings(elem, bindings);
            }
        },
        Pat::TupleStruct(pat_tuple_struct) => {
            for elem in &pat_tuple_struct.elems {
                collect_pat_bindings(elem, bindings);
            }
        },
        Pat::Struct(pat_struct) => {
            for field in &pat_struct.fields {
                collect_pat_bindings(&field.pat, bindings);
            }
        },
        Pat::Or(pat_or) => {
            for case in &pat_or.cases {
                collect_pat_bindings(case, bindings);
            }
        },
        Pat::Reference(pat_reference) => collect_pat_bindings(&pat_reference.pat, bindings),
        Pat::Slice(pat_slice) => {
            for elem in &pat_slice.elems {
                collect_pat_bindings(elem, bindings);
            }
        },
        Pat::Type(pat_type) => collect_pat_bindings(&pat_type.pat, bindings),
        Pat::Paren(pat_paren) => collect_pat_bindings(&pat_paren.pat, bindings),
        _ => {},
    }
}

fn collect_fn_param_bindings<'a>(
    inputs: impl IntoIterator<Item = &'a FnArg>,
    bindings: &mut BTreeSet<String>,
) {
    for fn_arg in inputs {
        if let FnArg::Typed(pat_type) = fn_arg {
            collect_pat_bindings(&pat_type.pat, bindings);
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::collections::BTreeMap;

    use proc_macro2::TokenStream;
    use syn::Item;
    use syn::Stmt;
    use syn::visit::Visit;
    use tempfile::TempDir;

    use super::CrateSources;
    use super::ImportedNames;
    use super::ReferenceCollector;
    use super::bare_reference;
    use crate::fixes::imports::ImportSource;
    use crate::rust_syntax::ParsedSources;

    /// A library that defines the functions that the test sources import.
    struct ImportedFunctions {
        directory: TempDir,
        sources:   ParsedSources,
    }

    impl ImportedFunctions {
        fn new() -> anyhow::Result<Self> {
            let directory = tempfile::tempdir()?;
            std::fs::write(
                directory.path().join("lib.rs"),
                "mod checks { pub fn helper() {} pub fn threshold() {} }\n\
                 mod rows { pub fn row() {} }\n\
                 mod util { pub fn run() {} }\n",
            )?;
            Ok(Self {
                directory,
                sources: ParsedSources::default(),
            })
        }

        fn crate_sources(&self) -> CrateSources<'_> {
            CrateSources {
                source_root: self.directory.path(),
                sources:     &self.sources,
            }
        }
    }

    fn imported_names(functions: &[&str]) -> ImportedNames {
        ImportedNames {
            functions:       functions.iter().map(|&name| name.to_owned()).collect(),
            written_modules: BTreeMap::new(),
            inline_calls:    BTreeMap::new(),
        }
    }

    #[test]
    fn conditional_bindings_resolve_initializers_chains_bodies_and_else_separately()
    -> anyhow::Result<()> {
        for body in [
            "if let Ok(mut row) = /* import */row() { use_row(row); } else { /* import */row(); } /* import */row();",
            "if let Some(ref row @ Row { .. }) = /* import */row() && ready(row) && let Some(next) = other(row) && ready(row) { use_row(row); } else if let Some(row) = /* import */row() { use_row(row); } else { /* import */row(); } /* import */row();",
            "while let Some((ref row, _)) = /* import */row() && ready(row) { use_row(row); } /* import */row();",
            "while let Some(Row { value: row @ Some(_), .. }) = /* import */row() { use_row(row); } /* import */row();",
            "if let Some([row, ..]) = /* import */row() { assert!(ready(row)); if let Some(row) = other(row) { use_row(row); } use_row(row); } /* import */row();",
        ] {
            assert_import_references(body)?;
        }
        Ok(())
    }

    #[test]
    fn existing_binding_forms_keep_locals_and_resolve_only_outer_import_uses() -> anyhow::Result<()>
    {
        for body in [
            "{ let mut row = /* import */row(); use_row(row); } /* import */row();",
            "{ let Some(ref row) = /* import */row() else { /* import */row(); return; }; use_row(row); } /* import */row();",
            "match /* import */row() { Some(row @ Row { .. }) if ready(row) => use_row(row), _ => { /* import */row(); } } /* import */row();",
            "let closure = |(ref row, _): (Row, ())| { use_row(row); }; /* import */row();",
            "for Row { value: ref row, .. } in /* import */row() { use_row(row); } /* import */row();",
            "fn nested((mut row, _): (Row, ())) { use_row(row); } /* import */row();",
        ] {
            assert_import_references(body)?;
        }
        Ok(())
    }

    #[test]
    fn match_guard_bindings_reach_the_rest_of_the_guard_and_the_body() -> anyhow::Result<()> {
        assert_import_references(
            "match value { Some(next) if let Some(row) = /* import */row() && ready(row) => use_row(row), _ => { /* import */row(); } }",
        )
    }

    fn assert_import_references(body: &str) -> anyhow::Result<()> {
        let text = format!("use crate::rows::row; fn inspect() {{ {body} }}");
        let syntax = syn::parse_file(&text)?;
        let source = ImportSource::new(&text);
        let names = imported_names(&["row"]);
        let imported_functions = ImportedFunctions::new()?;
        let mut collector =
            ReferenceCollector::new(&source, imported_functions.crate_sources(), &[], &names);
        collector.visit_file(&syntax);
        let actual = collector
            .references?
            .into_iter()
            .map(|reference| reference.bare_reference.byte_start)
            .collect::<Vec<_>>();
        let expected = text
            .match_indices("/* import */row")
            .map(|(start, _)| start + "/* import */".len())
            .collect::<Vec<_>>();
        assert_eq!(actual, expected, "{text}");
        Ok(())
    }

    #[test]
    fn match_guard_uses_pattern_bindings_as_local_scope() {
        let source = r"
use crate::checks::helper;
use crate::checks::threshold;
fn inspect(value: i32) {
    match value {
        threshold if helper(threshold) => helper(threshold),
    }
}
";
        let file = syn::parse_file(source).expect("parse fixture");
        let indexed = ImportSource::new(source);
        let imported_names = imported_names(&["helper", "threshold"]);
        let imported_functions = ImportedFunctions::new().expect("write the library");
        let mut collector = ReferenceCollector::new(
            &indexed,
            imported_functions.crate_sources(),
            &[],
            &imported_names,
        );

        collector.visit_file(&file);

        let references = collector.references.expect("valid reference positions");
        assert_eq!(references.len(), 2);
        assert!(
            references
                .iter()
                .all(|reference| reference.bare_reference.name == "helper")
        );
    }
    #[test]
    fn a_call_of_a_local_binding_in_the_root_scope_is_no_import_reference() -> anyhow::Result<()> {
        let text = "fn f() { let run = || {}; run(); }";
        let syntax = syn::parse_file(text).expect("parse fixture");
        let source = ImportSource::new(text);
        let names = imported_names(&["run"]);
        let imported_functions = ImportedFunctions::new()?;
        let mut collector =
            ReferenceCollector::new(&source, imported_functions.crate_sources(), &[], &names);
        collector.scopes.exit();
        let Item::Fn(function) = &syntax.items[0] else {
            anyhow::bail!("expected a function");
        };
        let Stmt::Local(local) = &function.block.stmts[0] else {
            anyhow::bail!("expected a local binding");
        };
        collector.visit_local(local);
        collector.visit_expr(&syn::parse_str("run()").expect("parse call"));
        assert!(collector.references.expect("valid positions").is_empty());
        Ok(())
    }

    #[test]
    fn reference_collection_rejects_mismatched_source_and_restores_nested_bindings() {
        let text = "use crate::util::run; fn f() { run(); { let run = || {}; run(); } run(); }";
        let syntax = syn::parse_file(text).expect("parse fixture");
        let source = ImportSource::new(text);
        let names = imported_names(&["run"]);
        let imported_functions = ImportedFunctions::new().expect("write the library");
        let mut collector =
            ReferenceCollector::new(&source, imported_functions.crate_sources(), &[], &names);
        collector.visit_file(&syntax);
        let references = collector.references.expect("valid positions");
        assert_eq!(references.len(), 2);
        assert!(references.iter().all(|reference| {
            let bare_reference = &reference.bare_reference;
            &text[bare_reference.byte_start..bare_reference.byte_end] == "run"
        }));
        let wrong_source = ImportSource::new("");
        let mut collector = ReferenceCollector::new(
            &wrong_source,
            imported_functions.crate_sources(),
            &[],
            &names,
        );
        collector.visit_file(&syntax);
        assert!(collector.references.is_err());
        let tokens: TokenStream = "run()".parse().expect("parse tokens");
        assert!(
            bare_reference::collect_bare_refs_from_tokens(
                &tokens,
                &wrong_source,
                &names.functions,
                0,
                &mut Vec::new(),
            )
            .is_err()
        );
    }
}
