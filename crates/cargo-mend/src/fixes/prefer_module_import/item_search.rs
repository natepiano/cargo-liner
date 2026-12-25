use std::collections::BTreeSet;

use syn::Fields;
use syn::ForeignItem;
use syn::Ident;
use syn::Item;
use syn::ItemUse;
use syn::Visibility;
use syn::ext::IdentExt;

use super::support::CanonicalModulePath;
use super::support::CrateSources;
use super::support::ModuleResolver;
use crate::fixes::facade_redirect;
use crate::fixes::imports;
use crate::fixes::imports::UseBinding;
use crate::rust_syntax;

/// The item that an `ItemSearch` looks for by name.
#[derive(Clone, Copy)]
enum SearchedItem<'a> {
    Value,
    Enum,
    /// A module that is not one of these modules.
    ModuleExcept(&'a BTreeSet<CanonicalModulePath>),
}

impl SearchedItem<'_> {
    /// Whether `item` in `module` declares this item with `name`.
    fn is_declared_by(self, item: &Item, module: &[String], name: &str) -> bool {
        match self {
            Self::Value => value_ident(item).is_some_and(|ident| ident.unraw() == name),
            Self::Enum => {
                matches!(item, Item::Enum(item_enum) if item_enum.ident.unraw() == name)
            },
            Self::ModuleExcept(excluded) => {
                let Item::Mod(item_mod) = item else {
                    return false;
                };
                let mut declared = module.to_vec();
                declared.push(name.to_owned());
                item_mod.ident.unraw() == name && !excluded.contains(&CanonicalModulePath(declared))
            },
        }
    }

    /// The answer of a search when mend cannot list the names of a module.
    const fn unlisted_answer(self) -> bool {
        match self {
            Self::Value => true,
            Self::Enum | Self::ModuleExcept(_) => false,
        }
    }
}

/// One name that `reader` looks for in `module`.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct ItemQuery {
    module: Vec<String>,
    name:   String,
    reader: Vec<String>,
}

/// Whether `ItemSearch::any_item` found the declaration of a module in its files.
enum ModuleItems {
    Listed,
    Missing,
}

/// A search for an item through the imports and globs of modules. `visited` ends import cycles.
struct ItemSearch<'a> {
    crate_sources: CrateSources<'a>,
    searched_item: SearchedItem<'a>,
    visited:       BTreeSet<ItemQuery>,
}

impl<'a> ItemSearch<'a> {
    const fn new(crate_sources: CrateSources<'a>, searched_item: SearchedItem<'a>) -> Self {
        Self {
            crate_sources,
            searched_item,
            visited: BTreeSet::new(),
        }
    }

    /// Whether the module at `module_path` can supply the searched item as `name` to `reader`.
    fn finds(&mut self, module_path: &[String], name: &str, reader: &[String]) -> bool {
        let name = rust_syntax::unraw_name(name);
        let reader = rust_syntax::unraw_segments(reader);
        if !self.visited.insert(ItemQuery {
            module: module_path.to_vec(),
            name:   name.to_owned(),
            reader: reader.clone(),
        }) {
            return false;
        }
        let searched_item = self.searched_item;
        self.any_item(module_path, |search, module, item| match item {
            Item::Use(item_use) => {
                // A private `use` binds nothing outside its module.
                (!matches!(item_use.vis, Visibility::Inherited) || reader.starts_with(module))
                    && imports::collect_use_bindings(&item_use.tree)
                        .iter()
                        .any(|use_binding| search.use_finds(item_use, use_binding, module, name))
            },
            Item::ForeignMod(foreign_mod) if matches!(searched_item, SearchedItem::Value) => {
                foreign_mod
                    .items
                    .iter()
                    .any(|foreign_item| match foreign_item {
                        ForeignItem::Macro(_) | ForeignItem::Verbatim(_) => true,
                        _ => foreign_value_ident(foreign_item)
                            .is_some_and(|ident| ident.unraw() == name),
                    })
            },
            // Only a `macro_rules!` definition has a name. Each other macro can declare any item.
            Item::Macro(item_macro) => {
                item_macro.ident.is_none() && searched_item.unlisted_answer()
            },
            Item::Verbatim(_) => searched_item.unlisted_answer(),
            _ => searched_item.is_declared_by(item, module, name),
        })
    }

    /// Whether `use_binding` of `item_use` in `module` can bind the searched item as `name`.
    fn use_finds(
        &mut self,
        item_use: &ItemUse,
        use_binding: &UseBinding,
        module: &[String],
        name: &str,
    ) -> bool {
        if use_binding
            .name()
            .is_some_and(|bound| rust_syntax::unraw_name(bound) != rust_syntax::unraw_name(name))
        {
            return false;
        }
        if item_use.leading_colon.is_some() {
            return self.searched_item.unlisted_answer();
        }
        let segments = imports::path_segments(use_binding.path());
        let Some(target) = facade_redirect::absolute_use_path(module, &segments) else {
            return self.searched_item.unlisted_answer();
        };
        match use_binding {
            UseBinding::Glob { .. } => self.finds(&target, name, module),
            UseBinding::Named { .. } => target
                .split_last()
                .is_some_and(|(leaf, parent)| self.finds(parent, leaf, module)),
        }
    }

    /// Whether `is_match` accepts an item of the module at `module_path`. The answer is
    /// `unlisted_answer` when mend cannot read that module. `is_match` gets the path of the module
    /// that declares the item.
    fn any_item(
        &mut self,
        module_path: &[String],
        mut is_match: impl FnMut(&mut Self, &[String], &Item) -> bool,
    ) -> bool {
        let crate_sources = self.crate_sources;
        let unlisted_answer = self.searched_item.unlisted_answer();
        let modules = ModuleResolver::new(crate_sources).resolve_path(module_path);
        let module_map = crate_sources.sources.module_map(crate_sources.source_root);
        (modules.is_empty() && unlisted_answer)
            || modules.iter().any(|CanonicalModulePath(module)| {
                let mut module_items = ModuleItems::Missing;
                let is_found = module_map.module_ancestors(module).any(|(file, mount)| {
                    let Ok(source) = crate_sources.sources.source(file) else {
                        return unlisted_answer;
                    };
                    let Ok(syntax) = source.syntax() else {
                        return unlisted_answer;
                    };
                    let item_lists = every_inline_module(&syntax.items, &module[mount.len()..]);
                    if !item_lists.is_empty() {
                        module_items = ModuleItems::Listed;
                    }
                    item_lists
                        .into_iter()
                        .flatten()
                        .any(|item| is_match(self, module, item))
                });
                is_found
                    || match module_items {
                        ModuleItems::Listed => false,
                        ModuleItems::Missing => unlisted_answer,
                    }
            })
    }
}

/// Whether the module at `module_path` can supply a value `name` to code in the module `reader`.
///
/// `false` proves that it supplies none. The answer is `true` when mend cannot list the names, as
/// for an item macro or a glob of an external crate. An item behind a `cfg` counts in every build.
pub(in crate::fixes) fn can_supply_value(
    crate_sources: CrateSources<'_>,
    module_path: &[String],
    name: &str,
    reader: &[String],
) -> bool {
    ItemSearch::new(crate_sources, SearchedItem::Value).finds(module_path, name, reader)
}

/// Whether the module at `module_path` supplies a module other than `absolute_module`, with the
/// same name, to code in the module `reader`. The answer is `false` when mend cannot list the
/// names.
pub(super) fn supplies_other_module(
    crate_sources: CrateSources<'_>,
    module_path: &[String],
    absolute_module: &[String],
    reader: &[String],
) -> bool {
    // `absolute_module` can go through a re-export, but the search finds declared modules.
    let imported_modules = ModuleResolver::new(crate_sources).resolve_path(absolute_module);
    absolute_module.last().is_some_and(|name| {
        ItemSearch::new(crate_sources, SearchedItem::ModuleExcept(&imported_modules)).finds(
            module_path,
            name,
            reader,
        )
    })
}

/// Whether a glob of the module at `module_path` can supply a private import of the module at
/// `target_module`, directly or through more globs. Only `target_module` and the modules below it
/// see such an import.
///
/// The answer is `true` when mend cannot list the items of a module. An enum has no globs.
pub(in crate::fixes) fn globs_reach_module(
    crate_sources: CrateSources<'_>,
    module_path: &[String],
    target_module: &[String],
    external_crates: &BTreeSet<String>,
) -> bool {
    let target_module = rust_syntax::unraw_segments(target_module);
    let mut visited = BTreeSet::new();
    let mut unread = vec![module_path.to_vec()];
    while let Some(module_path) = unread.pop() {
        if !visited.insert(module_path.clone()) {
            continue;
        }
        let modules = ModuleResolver::new(crate_sources).resolve_path(&module_path);
        if modules
            .iter()
            .any(|CanonicalModulePath(module)| *module == target_module)
        {
            return true;
        }
        let sees_import = if modules.is_empty() {
            !names_enum(crate_sources, &module_path)
        } else {
            modules
                .iter()
                .any(|CanonicalModulePath(module)| module.starts_with(&target_module))
        };
        if !sees_import {
            continue;
        }
        let is_unlisted = ItemSearch::new(crate_sources, SearchedItem::Value).any_item(
            &module_path,
            |_, module, item| {
                if let Item::Use(item_use) = item
                    && item_use.leading_colon.is_none()
                {
                    unread.extend(
                        imports::collect_use_bindings(&item_use.tree)
                            .iter()
                            .filter(|use_binding| matches!(use_binding, UseBinding::Glob { .. }))
                            .map(|use_binding| imports::path_segments(use_binding.path()))
                            .filter(|segments| {
                                segments.first().is_none_or(|first_name| {
                                    !imports::names_external_crate(first_name, external_crates)
                                })
                            })
                            .filter_map(|segments| {
                                facade_redirect::absolute_use_path(module, &segments)
                            }),
                    );
                }
                false
            },
        );
        if is_unlisted {
            return true;
        }
    }
    false
}

/// Whether `path` names an enum that its parent module declares or imports.
fn names_enum(crate_sources: CrateSources<'_>, path: &[String]) -> bool {
    path.split_last().is_some_and(|(name, module)| {
        ItemSearch::new(crate_sources, SearchedItem::Enum).finds(module, name, module)
    })
}

/// Whether a glob of the module at `module_path` can supply a value `name` to that module. The
/// answer is `true` in the same cases as for `can_supply_value`.
pub(super) fn can_glob_supply_value(
    crate_sources: CrateSources<'_>,
    module_path: &[String],
    name: &str,
) -> bool {
    ItemSearch::new(crate_sources, SearchedItem::Value).any_item(
        module_path,
        |search, module, item| match item {
            Item::Use(item_use) => imports::collect_use_bindings(&item_use.tree)
                .iter()
                .filter(|use_binding| matches!(use_binding, UseBinding::Glob { .. }))
                .any(|use_binding| search.use_finds(item_use, use_binding, module, name)),
            _ => false,
        },
    )
}

/// The name of the value that `item` declares. A tuple or unit struct declares its constructor.
pub(in crate::fixes) const fn value_ident(item: &Item) -> Option<&Ident> {
    match item {
        Item::Const(item_const) => Some(&item_const.ident),
        Item::Fn(item_fn) => Some(&item_fn.sig.ident),
        Item::Static(item_static) => Some(&item_static.ident),
        Item::Struct(item_struct) => match item_struct.fields {
            Fields::Named(_) => None,
            Fields::Unnamed(_) | Fields::Unit => Some(&item_struct.ident),
        },
        _ => None,
    }
}

/// The name of the function or static that an `extern` block declares with `foreign_item`.
pub(in crate::fixes) const fn foreign_value_ident(foreign_item: &ForeignItem) -> Option<&Ident> {
    match foreign_item {
        ForeignItem::Fn(foreign_item_fn) => Some(&foreign_item_fn.sig.ident),
        ForeignItem::Static(foreign_item_static) => Some(&foreign_item_static.ident),
        _ => None,
    }
}

/// The items of each inline module that `segments` names below `items`. Two `cfg` gates can give
/// one path to two modules.
fn every_inline_module<'a>(items: &'a [Item], segments: &[String]) -> Vec<&'a [Item]> {
    segments.iter().fold(vec![items], |item_lists, segment| {
        item_lists
            .into_iter()
            .flatten()
            .filter_map(|item| match item {
                Item::Mod(item_mod)
                    if item_mod.ident.unraw() == rust_syntax::unraw_name(segment) =>
                {
                    item_mod
                        .content
                        .as_ref()
                        .map(|(_, content)| content.as_slice())
                },
                _ => None,
            })
            .collect()
    })
}
