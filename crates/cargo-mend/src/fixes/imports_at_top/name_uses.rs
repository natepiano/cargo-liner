use std::cell::OnceCell;
use std::collections::BTreeSet;
use std::mem;

use proc_macro2::LineColumn;
use proc_macro2::TokenStream;
use proc_macro2::TokenTree;
use syn::Arm;
use syn::Attribute;
use syn::Block;
use syn::ExprClosure;
use syn::ExprForLoop;
use syn::ExprIf;
use syn::ExprLet;
use syn::ExprPath;
use syn::ExprWhile;
use syn::File;
use syn::ForeignItem;
use syn::GenericParam;
use syn::Generics;
use syn::Ident;
use syn::ImplItem;
use syn::Item;
use syn::ItemMod;
use syn::ItemUse;
use syn::Local;
use syn::Macro;
use syn::Meta;
use syn::PatIdent;
use syn::PatTupleStruct;
use syn::Path;
use syn::QSelf;
use syn::Stmt;
use syn::TraitItem;
use syn::TypePath;
use syn::UseTree;
use syn::ext::IdentExt;
use syn::spanned::Spanned;
use syn::visit;
use syn::visit::Visit;

use crate::fixes::facade_redirect;
use crate::fixes::imports;
use crate::fixes::imports::UseBinding;
use crate::fixes::inline_path_qualified_type;
use crate::fixes::inline_path_qualified_type::BlockBinding;
use crate::fixes::inline_path_qualified_type::MacroBindings;
use crate::fixes::inline_path_qualified_type::MacroImports;
use crate::fixes::prefer_module_import;
use crate::fixes::prefer_module_import::CrateSources;
use crate::rust_syntax;

/// The module that gets the moved import, and what a path in it can name.
#[derive(Clone, Copy)]
pub(super) struct TargetModule<'a> {
    pub(super) syntax:          &'a File,
    pub(super) macro_bindings:  &'a MacroBindings,
    pub(super) path:            &'a [String],
    pub(super) crate_sources:   CrateSources<'a>,
    pub(super) external_crates: &'a BTreeSet<String>,
}

/// Whether the target module has the same import in each build before the move.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ExistingImport {
    Present,
    Absent,
}

/// Whether the target module can resolve the first name of the import path.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FirstName {
    Proven,
    /// A macro of a block can declare the name.
    Unproven,
}

/// One name that the moved import binds.
#[derive(Clone, Copy)]
pub(super) struct MovedName<'a> {
    pub(super) name:            &'a str,
    /// The written path, without a leading `::`.
    pub(super) path:            &'a str,
    /// The start of the `use` item in its file.
    pub(super) item_start:      LineColumn,
    pub(super) existing_import: ExistingImport,
    pub(super) first_name:      FirstName,
}

/// Whether the move of an import changes what a use of its name means.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum MoveConflict {
    Absent,
    /// The use can change only when the import supplies a value.
    WithValue,
    Present,
}

impl<'a> TargetModule<'a> {
    /// Whether the move of the import of `moved_name` to this module changes what a use means.
    pub(super) fn move_conflict(self, moved_name: MovedName<'a>) -> MoveConflict {
        let items = innermost_module_items(self.syntax, moved_name.item_start);
        let mut name_uses = NameUses {
            target_module: self,
            moved_name,
            macro_imports: MacroImports::collect(items),
            child_modules: Vec::new(),
            binders: Vec::new(),
            path_uses: PathUses::default(),
            move_conflict: MoveConflict::Absent,
        };
        for item in items {
            name_uses.visit_item(item);
        }
        // The moved import supplies a module or a type, which hides the crate.
        if name_uses.path_uses.moved_import == Presence::Present
            && name_uses.path_uses.crate_name == Presence::Present
        {
            return MoveConflict::Present;
        }
        name_uses.move_conflict
    }
}

/// How code uses the name.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NameUse {
    Value,
    Type,
    /// The first name of a longer path.
    PathPrefix,
    Macro,
    /// A token of a macro or an attribute, or a `use` of the name.
    Unknown,
}

/// Whether a glob can supply the moved import.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GlobReach {
    TargetModule,
    OtherNames,
}

/// The module that a glob import reads.
struct GlobModule {
    path:       Vec<String>,
    /// The first use that needs the answer sets it.
    glob_reach: OnceCell<GlobReach>,
}

/// A declaration of the name, or a boundary of name lookup.
enum Binder {
    /// Code in an item does not see the variables and generics around it.
    ItemBoundary,
    Variable,
    GenericType,
    ValueItem,
    TypeItem,
    LocalMacro,
    Import,
    /// The `use` item that moves. `block_macros` tells whether a macro of its block can declare a
    /// name.
    MovedImport {
        block_macros: BlockBinding,
    },
    /// A macro of the block can declare the name.
    BlockMacros,
    Glob(GlobModule),
}

impl Binder {
    /// Whether `name_use` finds this declaration.
    const fn supplies(&self, name_use: NameUse) -> bool {
        match self {
            Self::Import => true,
            Self::Variable | Self::ValueItem => {
                matches!(name_use, NameUse::Value | NameUse::Unknown)
            },
            Self::GenericType | Self::TypeItem => matches!(
                name_use,
                NameUse::Type | NameUse::PathPrefix | NameUse::Unknown
            ),
            Self::LocalMacro => matches!(name_use, NameUse::Macro | NameUse::Unknown),
            Self::ItemBoundary | Self::MovedImport { .. } | Self::BlockMacros | Self::Glob(_) => {
                false
            },
        }
    }
}

/// A module below the target module that encloses the current code.
struct ChildModule {
    path:    Vec<String>,
    binders: Vec<Binder>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Presence {
    #[default]
    Absent,
    Present,
}

/// The path uses that decide whether an import such as `use tools::tools` hides the crate `tools`.
#[derive(Default)]
struct PathUses {
    /// The moved import is the first name of a path, or a type.
    moved_import: Presence,
    /// Other code of the module starts a path with the crate.
    crate_name:   Presence,
}

/// Whether a binder is in the innermost item around the current code.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CodePosition {
    InItem,
    OutsideItem,
}

/// Follows each use of one name in the target module and in the modules below it.
struct NameUses<'a> {
    target_module: TargetModule<'a>,
    moved_name:    MovedName<'a>,
    macro_imports: MacroImports,
    child_modules: Vec<ChildModule>,
    /// The binders between the current module and the current code, outermost first.
    binders:       Vec<Binder>,
    path_uses:     PathUses,
    move_conflict: MoveConflict,
}

impl NameUses<'_> {
    fn is_name(&self, ident: &Ident) -> bool { ident.unraw() == self.moved_name.name }

    fn scoped(&mut self, visit: impl FnOnce(&mut Self)) {
        let outer = self.binders.len();
        visit(self);
        self.binders.truncate(outer);
    }

    fn record(&mut self, name_use: NameUse) {
        if self.move_conflict == MoveConflict::Present {
            return;
        }
        let move_conflict = self.use_conflict(name_use);
        self.move_conflict = self.move_conflict.max(move_conflict);
    }

    /// Looks outward from the current code for the declaration that `name_use` finds, before and
    /// after the move.
    fn use_conflict(&mut self, name_use: NameUse) -> MoveConflict {
        let mut moved_import = Presence::Absent;
        let mut code_position = CodePosition::InItem;
        let mut globs = Vec::new();
        for binder in self.binders.iter().rev() {
            match binder {
                Binder::ItemBoundary => code_position = CodePosition::OutsideItem,
                Binder::MovedImport { .. } => moved_import = Presence::Present,
                Binder::BlockMacros if moved_import == Presence::Present => {
                    return MoveConflict::Present;
                },
                Binder::Glob(glob_module) => globs.push(glob_module),
                Binder::Variable | Binder::GenericType
                    if code_position == CodePosition::OutsideItem => {},
                Binder::Variable
                    if moved_import == Presence::Present && binder.supplies(name_use) =>
                {
                    return MoveConflict::WithValue;
                },
                Binder::GenericType
                    if moved_import == Presence::Present && binder.supplies(name_use) =>
                {
                    return MoveConflict::Present;
                },
                _ if binder.supplies(name_use) => return MoveConflict::Absent,
                _ => {},
            }
        }
        if moved_import == Presence::Present {
            if matches!(name_use, NameUse::Type | NameUse::PathPrefix) {
                self.path_uses.moved_import = Presence::Present;
            }
            return MoveConflict::Absent;
        }
        if !self.reaches_target(name_use, self.child_modules.len(), &globs)
            || self.moved_name.existing_import == ExistingImport::Present
        {
            return MoveConflict::Absent;
        }
        if self.keeps_meaning(name_use) {
            if name_use == NameUse::PathPrefix && self.moved_name.path != self.moved_name.name {
                self.path_uses.crate_name = Presence::Present;
            }
            return MoveConflict::Absent;
        }
        match name_use {
            NameUse::Value => MoveConflict::WithValue,
            NameUse::Type | NameUse::PathPrefix | NameUse::Macro | NameUse::Unknown => {
                MoveConflict::Present
            },
        }
    }

    /// Whether a name that no block binds can come from the target module. `depth` is the number
    /// of child modules around the use, and `block_globs` are the globs of its blocks.
    fn reaches_target(&self, name_use: NameUse, depth: usize, block_globs: &[&GlobModule]) -> bool {
        let Some(child_index) = depth.checked_sub(1) else {
            return true;
        };
        let child_module = &self.child_modules[child_index];
        if child_module
            .binders
            .iter()
            .any(|binder| binder.supplies(name_use))
        {
            return false;
        }
        child_module
            .binders
            .iter()
            .filter_map(|binder| match binder {
                Binder::Glob(glob_module) => Some(glob_module),
                _ => None,
            })
            .chain(block_globs.iter().copied())
            .any(|glob_module| {
                self.child_modules[..child_index]
                    .iter()
                    .position(|enclosing| enclosing.path == glob_module.path)
                    .map_or_else(
                        || {
                            *glob_module
                                .glob_reach
                                .get_or_init(|| self.glob_reach(&glob_module.path))
                                == GlobReach::TargetModule
                        },
                        |enclosing| self.reaches_target(name_use, enclosing + 1, &[]),
                    )
            })
    }

    fn glob_reach(&self, glob_path: &[String]) -> GlobReach {
        if prefer_module_import::globs_reach_module(
            self.target_module.crate_sources,
            glob_path,
            self.target_module.path,
            self.target_module.external_crates,
        ) {
            GlobReach::TargetModule
        } else {
            GlobReach::OtherNames
        }
    }

    /// Whether a use that nothing in the target module binds has the same meaning beside the
    /// import.
    ///
    /// - An import such as `use anyhow::anyhow` does not hide the crate `anyhow`. `PathUses` finds
    ///   the imports that hide it.
    /// - A macro or derive of the standard library is also the prelude macro of its name.
    /// - A module such as `std::str` does not hide the primitive type of its name.
    fn keeps_meaning(&self, name_use: NameUse) -> bool {
        let (first_name, rest) = self
            .moved_name
            .path
            .split_once("::")
            .map_or((self.moved_name.path, None), |(first_name, rest)| {
                (first_name, Some(rest))
            });
        let is_standard = matches!(first_name, "std" | "core" | "alloc");
        match name_use {
            NameUse::PathPrefix => rust_syntax::unraw_name(first_name) == self.moved_name.name,
            NameUse::Macro => is_standard,
            NameUse::Type | NameUse::Unknown => is_standard && rest == Some(self.moved_name.name),
            NameUse::Value => false,
        }
    }

    /// The path of the module that the code is in.
    fn current_path(&self) -> &[String] {
        self.child_modules
            .last()
            .map_or(self.target_module.path, |child_module| {
                child_module.path.as_slice()
            })
    }

    /// Whether `item_use` is the `use` item that moves. A child file can have a `use` at the same
    /// position.
    fn is_moved_import(&self, item_use: &ItemUse) -> bool {
        self.child_modules.is_empty() && item_use.span().start() == self.moved_name.item_start
    }

    /// The binders that `item` puts in its block or module. A declaration with a `cfg` gate does
    /// not count, because other builds do not have it.
    fn item_binders(&self, item: &Item) -> Vec<Binder> {
        let is_gated = imports::item_attributes(item)
            .iter()
            .any(imports::is_conditional);
        let mut binders = Vec::new();
        match item {
            Item::Use(item_use) => {
                for use_binding in imports::collect_use_bindings(&item_use.tree) {
                    match &use_binding {
                        UseBinding::Glob { path } => {
                            binders.extend(self.glob_module(item_use, path).map(Binder::Glob));
                        },
                        UseBinding::Named { name, .. } => {
                            if !is_gated && rust_syntax::unraw_name(name) == self.moved_name.name {
                                binders.push(Binder::Import);
                            }
                        },
                    }
                }
            },
            _ if is_gated => {},
            Item::ForeignMod(foreign_mod) => {
                binders.extend(
                    foreign_mod
                        .items
                        .iter()
                        .filter_map(prefer_module_import::foreign_value_ident)
                        .filter(|ident| self.is_name(ident))
                        .map(|_| Binder::ValueItem),
                );
            },
            Item::Macro(item_macro) => {
                if item_macro
                    .ident
                    .as_ref()
                    .is_some_and(|ident| self.is_name(ident))
                {
                    binders.push(Binder::LocalMacro);
                }
            },
            _ => {
                if prefer_module_import::value_ident(item).is_some_and(|ident| self.is_name(ident))
                {
                    binders.push(Binder::ValueItem);
                }
                if !matches!(item, Item::Const(_) | Item::Fn(_) | Item::Static(_))
                    && inline_path_qualified_type::declared_item_name(item)
                        .is_some_and(|ident| self.is_name(ident))
                {
                    binders.push(Binder::TypeItem);
                }
            },
        }
        binders
    }

    /// The module that the glob `path` of `item_use` reads. An external crate cannot supply a name
    /// of the target module.
    fn glob_module(&self, item_use: &ItemUse, path: &str) -> Option<GlobModule> {
        let segments = imports::path_segments(path);
        if item_use.leading_colon.is_some()
            || segments.first().is_some_and(|first_name| {
                imports::names_external_crate(first_name, self.target_module.external_crates)
            })
        {
            return None;
        }
        let module = facade_redirect::absolute_use_path(self.current_path(), &segments)?;
        Some(GlobModule {
            path:       rust_syntax::unraw_segments(&module),
            glob_reach: OnceCell::new(),
        })
    }

    fn visit_child_module(&mut self, path: Vec<String>, items: &[Item]) {
        self.child_modules.push(ChildModule {
            path,
            binders: Vec::new(),
        });
        let binders = items
            .iter()
            .flat_map(|item| self.item_binders(item))
            .collect();
        if let Some(child_module) = self.child_modules.last_mut() {
            child_module.binders = binders;
        }
        let outer_binders = mem::take(&mut self.binders);
        for item in items {
            self.visit_item(item);
        }
        self.binders = outer_binders;
        self.child_modules.pop();
    }

    /// Visits the files of the child module at `path`. A file that mend cannot read has no use.
    /// A file without the name counts only for its child modules.
    fn visit_child_files(&mut self, path: &[String]) {
        let CrateSources {
            source_root,
            sources,
        } = self.target_module.crate_sources;
        let module_map = sources.module_map(source_root);
        for (file, mount) in module_map.module_ancestors(path) {
            if mount.len() != path.len() {
                continue;
            }
            if let Ok(source) = sources.source(file)
                && (source.text().contains(self.moved_name.name) || source.text().contains("mod "))
                && let Ok(syntax) = source.syntax()
            {
                self.visit_child_module(path.to_vec(), &syntax.items);
            }
        }
    }

    /// Records `path` when its first name is the name. `single_use` is the use of a path with one
    /// segment.
    fn record_path(&mut self, qself: Option<&QSelf>, path: &Path, single_use: NameUse) {
        // In `<Tool>::run`, no segment of the path is a name in scope.
        let starts_at_type = qself.is_some_and(|qself| qself.position == 0);
        if !starts_at_type
            && path.leading_colon.is_none()
            && let Some(first) = path.segments.first()
            && self.is_name(&first.ident)
        {
            self.record(if path.segments.len() > 1 {
                NameUse::PathPrefix
            } else {
                single_use
            });
        }
        if let Some(qself) = qself {
            self.visit_qself(qself);
        }
        visit::visit_path(self, path);
    }

    fn record_use_tree(&mut self, tree: &UseTree) {
        match tree {
            UseTree::Path(path) if self.is_name(&path.ident) => self.record(NameUse::PathPrefix),
            UseTree::Name(name) if self.is_name(&name.ident) => self.record(NameUse::Unknown),
            UseTree::Rename(rename) if self.is_name(&rename.ident) => {
                self.record(NameUse::Unknown);
            },
            UseTree::Group(group) => {
                for tree in &group.items {
                    self.record_use_tree(tree);
                }
            },
            UseTree::Path(_) | UseTree::Name(_) | UseTree::Rename(_) | UseTree::Glob(_) => {},
        }
    }

    /// Records the name in the tokens of a macro or an attribute. `single_use` is the use of a
    /// name that is not in a longer path.
    fn record_tokens(&mut self, tokens: TokenStream, single_use: NameUse) {
        let trees = tokens.into_iter().collect::<Vec<_>>();
        for (index, tree) in trees.iter().enumerate() {
            match tree {
                TokenTree::Group(group) => {
                    let is_derive = matches!(
                        index.checked_sub(1).and_then(|previous| trees.get(previous)),
                        Some(TokenTree::Ident(ident)) if ident == "derive"
                    );
                    let single_use = if is_derive {
                        NameUse::Macro
                    } else {
                        single_use
                    };
                    self.record_tokens(group.stream(), single_use);
                },
                TokenTree::Ident(ident) if self.is_name(ident) => {
                    if let Some(name_use) = token_use(&trees, index, single_use) {
                        self.record(name_use);
                    }
                },
                TokenTree::Literal(literal)
                    if format_string_uses(&literal.to_string(), self.moved_name.name) =>
                {
                    self.record(NameUse::Value);
                },
                TokenTree::Ident(_) | TokenTree::Literal(_) | TokenTree::Punct(_) => {},
            }
        }
    }

    /// Whether the pattern `node` can name a constant and not a new variable. By convention, a
    /// constant starts with an uppercase letter.
    fn can_name_constant(&self, node: &PatIdent) -> bool {
        node.by_ref.is_none()
            && node.mutability.is_none()
            && node.subpat.is_none()
            && self.moved_name.name.starts_with(char::is_uppercase)
    }

    /// Whether an import or an item around the current code supplies the constant.
    fn finds_constant(&self) -> bool {
        self.binders.iter().any(|binder| {
            matches!(
                binder,
                Binder::Import | Binder::ValueItem | Binder::MovedImport { .. }
            )
        })
    }

    fn visit_attributes(&mut self, attributes: &[Attribute]) {
        for attribute in attributes {
            self.visit_attribute(attribute);
        }
    }
}

impl Visit<'_> for NameUses<'_> {
    fn visit_item(&mut self, node: &Item) {
        self.scoped(|name_uses| {
            name_uses.binders.push(Binder::ItemBoundary);
            visit::visit_item(name_uses, node);
        });
    }

    fn visit_impl_item(&mut self, node: &ImplItem) {
        self.scoped(|name_uses| visit::visit_impl_item(name_uses, node));
    }

    fn visit_trait_item(&mut self, node: &TraitItem) {
        self.scoped(|name_uses| visit::visit_trait_item(name_uses, node));
    }

    fn visit_foreign_item(&mut self, node: &ForeignItem) {
        self.scoped(|name_uses| visit::visit_foreign_item(name_uses, node));
    }

    fn visit_item_mod(&mut self, node: &ItemMod) {
        self.visit_attributes(&node.attrs);
        let mut path = self.current_path().to_vec();
        path.push(node.ident.unraw().to_string());
        match &node.content {
            Some((_, items)) => self.visit_child_module(path, items),
            None => self.visit_child_files(&path),
        }
    }

    fn visit_item_use(&mut self, node: &ItemUse) {
        if self.is_moved_import(node) {
            let can_come_from_macro = self.binders.iter().any(|binder| {
                matches!(
                    binder,
                    Binder::BlockMacros
                        | Binder::MovedImport {
                            block_macros: BlockBinding::MayBind,
                        }
                )
            });
            if self.moved_name.first_name == FirstName::Unproven && can_come_from_macro {
                self.move_conflict = MoveConflict::Present;
            }
            return;
        }
        self.visit_attributes(&node.attrs);
        if node.leading_colon.is_none() {
            self.record_use_tree(&node.tree);
        }
    }

    fn visit_block(&mut self, node: &Block) {
        let items = node.stmts.iter().filter_map(|statement| match statement {
            Stmt::Item(item) => Some(item),
            Stmt::Local(_) | Stmt::Expr(..) | Stmt::Macro(_) => None,
        });
        let block_macros = inline_path_qualified_type::macro_binding(node, |path| {
            self.target_module
                .macro_bindings
                .binds_no_name(path, &self.macro_imports)
        });
        let holds_moved_import = items
            .clone()
            .any(|item| matches!(item, Item::Use(item_use) if self.is_moved_import(item_use)));
        let mut binders = Vec::new();
        if holds_moved_import {
            binders.push(Binder::MovedImport { block_macros });
        } else {
            if block_macros == BlockBinding::MayBind {
                binders.push(Binder::BlockMacros);
            }
            binders.extend(items.flat_map(|item| self.item_binders(item)));
        }
        self.scoped(|name_uses| {
            name_uses.binders.extend(binders);
            visit::visit_block(name_uses, node);
        });
    }

    fn visit_generics(&mut self, node: &Generics) {
        for parameter in &node.params {
            match parameter {
                GenericParam::Type(parameter) if self.is_name(&parameter.ident) => {
                    self.binders.push(Binder::GenericType);
                },
                // `syn` reads the argument `N` of `Tool<N>` as a type.
                GenericParam::Const(parameter) if self.is_name(&parameter.ident) => {
                    self.binders.extend([Binder::GenericType, Binder::Variable]);
                },
                GenericParam::Type(_) | GenericParam::Const(_) | GenericParam::Lifetime(_) => {},
            }
        }
        visit::visit_generics(self, node);
    }

    fn visit_expr_closure(&mut self, node: &ExprClosure) {
        self.scoped(|name_uses| visit::visit_expr_closure(name_uses, node));
    }

    fn visit_arm(&mut self, node: &Arm) {
        self.scoped(|name_uses| visit::visit_arm(name_uses, node));
    }

    fn visit_expr_if(&mut self, node: &ExprIf) {
        self.visit_attributes(&node.attrs);
        self.scoped(|name_uses| {
            name_uses.visit_expr(&node.cond);
            name_uses.visit_block(&node.then_branch);
        });
        if let Some((_, else_branch)) = &node.else_branch {
            self.visit_expr(else_branch);
        }
    }

    fn visit_expr_while(&mut self, node: &ExprWhile) {
        self.scoped(|name_uses| visit::visit_expr_while(name_uses, node));
    }

    fn visit_expr_for_loop(&mut self, node: &ExprForLoop) {
        self.visit_attributes(&node.attrs);
        self.visit_expr(&node.expr);
        self.scoped(|name_uses| {
            name_uses.visit_pat(&node.pat);
            name_uses.visit_block(&node.body);
        });
    }

    fn visit_expr_let(&mut self, node: &ExprLet) {
        self.visit_attributes(&node.attrs);
        self.visit_expr(&node.expr);
        self.visit_pat(&node.pat);
    }

    fn visit_local(&mut self, node: &Local) {
        self.visit_attributes(&node.attrs);
        // The variable is not in scope in its own initial value.
        if let Some(init) = &node.init {
            self.visit_expr(&init.expr);
            if let Some((_, diverge)) = &init.diverge {
                self.visit_expr(diverge);
            }
        }
        self.visit_pat(&node.pat);
    }

    fn visit_pat_ident(&mut self, node: &PatIdent) {
        self.visit_attributes(&node.attrs);
        if self.is_name(&node.ident) {
            let can_name_constant = self.can_name_constant(node);
            if can_name_constant {
                self.record(NameUse::Value);
            }
            if !can_name_constant || !self.finds_constant() {
                self.binders.push(Binder::Variable);
            }
        }
        if let Some((_, subpattern)) = &node.subpat {
            self.visit_pat(subpattern);
        }
    }

    fn visit_pat_tuple_struct(&mut self, node: &PatTupleStruct) {
        self.visit_attributes(&node.attrs);
        self.record_path(node.qself.as_ref(), &node.path, NameUse::Value);
        for element in &node.elems {
            self.visit_pat(element);
        }
    }

    fn visit_expr_path(&mut self, node: &ExprPath) {
        self.visit_attributes(&node.attrs);
        self.record_path(node.qself.as_ref(), &node.path, NameUse::Value);
    }

    fn visit_type_path(&mut self, node: &TypePath) {
        self.record_path(node.qself.as_ref(), &node.path, NameUse::Type);
    }

    fn visit_path(&mut self, node: &Path) { self.record_path(None, node, NameUse::Type); }

    fn visit_macro(&mut self, node: &Macro) {
        self.record_path(None, &node.path, NameUse::Macro);
        self.record_tokens(node.tokens.clone(), NameUse::Unknown);
    }

    fn visit_attribute(&mut self, node: &Attribute) {
        let path = node.path();
        if path.is_ident("doc") || path.is_ident("cfg") {
            return;
        }
        self.record_path(None, path, NameUse::Macro);
        match &node.meta {
            Meta::Path(_) => {},
            Meta::List(list) => {
                let single_use = if path.is_ident("derive") {
                    NameUse::Macro
                } else {
                    NameUse::Unknown
                };
                self.record_tokens(list.tokens.clone(), single_use);
            },
            Meta::NameValue(name_value) => self.visit_expr(&name_value.value),
        }
    }
}

/// The items of the innermost inline module that contains `position`.
fn innermost_module_items(syntax: &File, position: LineColumn) -> &[Item] {
    struct ModuleItems<'ast> {
        position: LineColumn,
        items:    &'ast [Item],
    }

    impl<'ast> Visit<'ast> for ModuleItems<'ast> {
        fn visit_item_mod(&mut self, node: &'ast ItemMod) {
            let span = node.span();
            if let Some((_, items)) = &node.content
                && (span.start()..span.end()).contains(&self.position)
            {
                self.items = items;
                visit::visit_item_mod(self, node);
            }
        }
    }

    let mut module_items = ModuleItems {
        position,
        items: &syntax.items,
    };
    module_items.visit_file(syntax);
    module_items.items
}

/// How the identifier at `index` uses its name. `None` means that it names no item in scope, as in
/// a longer path, a field, a method, a lifetime or a macro variable.
fn token_use(trees: &[TokenTree], index: usize, single_use: NameUse) -> Option<NameUse> {
    let is_punct = |position: Option<usize>, character: char| {
        matches!(
            position.and_then(|position| trees.get(position)),
            Some(TokenTree::Punct(punct)) if punct.as_char() == character
        )
    };
    let previous = index.checked_sub(1);
    let second_previous = index.checked_sub(2);
    let next = Some(index + 1);
    let second_next = Some(index + 2);
    let continues_path = is_punct(previous, ':') && is_punct(second_previous, ':');
    let is_member = is_punct(previous, '.') && !is_punct(second_previous, '.');
    if continues_path || is_member || is_punct(previous, '$') || is_punct(previous, '\'') {
        return None;
    }
    if is_punct(next, ':') {
        return is_punct(second_next, ':').then_some(NameUse::PathPrefix);
    }
    if is_punct(next, '!') && !is_punct(second_next, '=') {
        return Some(NameUse::Macro);
    }
    Some(single_use)
}

/// Whether a format string in the literal `text` captures `name`, as in `{name}`, `{name:?}` or
/// `{:name$}`.
fn format_string_uses(text: &str, name: &str) -> bool {
    text.match_indices(name).any(|(start, _)| {
        let before = text[..start].chars().next_back();
        let after = text[start + name.len()..].chars().next();
        let is_captured = before == Some('{') && matches!(after, Some('}' | ':'));
        let is_width = after == Some('$')
            && before.is_some_and(|character| !character.is_alphanumeric() && character != '_');
        is_captured || is_width
    })
}
