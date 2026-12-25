use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::Path;

use anyhow::Context;
use anyhow::Result;
use proc_macro2::LineColumn;
use syn::Item;
use syn::ItemMod;
use syn::ItemUse;
use syn::UseTree;
use syn::Visibility;
use syn::ext::IdentExt;

use crate::fixes::imports::ImportSource;
use crate::rust_syntax;
use crate::rust_syntax::ParsedSources;
use crate::rust_syntax::PathAnchor;

/// A crate's source root, and the sources its module files are read through.
#[derive(Clone, Copy)]
pub(in crate::fixes) struct CrateSources<'a> {
    pub(in crate::fixes) source_root: &'a Path,
    pub(in crate::fixes) sources:     &'a ParsedSources,
}

/// A flattened leaf import always names a leaf, including when it has no prefix.
/// Re-export lookup therefore never has to recover from an empty import path.
pub(super) struct FlattenedImport {
    pub(super) prefix: Vec<String>,
    pub(super) leaf:   String,
    pub(super) rename: Option<String>,
}

impl FlattenedImport {
    fn anchor(&self) -> PathAnchor {
        PathAnchor::from(self.prefix.first().unwrap_or(&self.leaf).as_str())
    }

    pub(super) fn absolute_path(&self, current_module_path: &[String]) -> Option<Vec<String>> {
        let segments = self.prefix.iter().chain(std::iter::once(&self.leaf));
        match self.anchor() {
            PathAnchor::Crate => Some(segments.skip(1).cloned().collect()),
            PathAnchor::Super => {
                // The required leaf can itself be the last ancestor navigation segment.
                let super_count = segments
                    .clone()
                    .take_while(|segment| *segment == "super")
                    .count();
                let retained = current_module_path.len().checked_sub(super_count)?;
                let mut absolute = current_module_path[..retained].to_vec();
                absolute.extend(segments.skip(super_count).cloned());
                Some(absolute)
            },
            PathAnchor::SelfMod | PathAnchor::SelfType | PathAnchor::Name => None,
        }
    }
}

/// A source-bound position validated before it can participate in an edit.
/// Missing lines and columns must be rejected, never repaired to byte zero.
pub(super) struct SourcePosition<'a> {
    byte:        usize,
    source_line: &'a str,
}

impl<'a> SourcePosition<'a> {
    pub(super) const fn byte(&self) -> usize { self.byte }

    pub(super) const fn source_line(&self) -> &'a str { self.source_line }
}

/// An ordered pair of positions checked together against one source owner.
pub(super) struct SourceSpan<'a> {
    start: SourcePosition<'a>,
    end:   usize,
}

impl<'a> SourceSpan<'a> {
    pub(super) const fn start(&self) -> &SourcePosition<'a> { &self.start }

    pub(super) const fn end(&self) -> usize { self.end }

    pub(super) fn new(
        source: &ImportSource<'a>,
        start: LineColumn,
        end: LineColumn,
    ) -> Result<Self> {
        let location = source
            .locate(start, end)
            .with_context(|| format!("invalid import source span {start:?}..{end:?}"))?;
        Ok(Self {
            start: SourcePosition {
                byte:        location.start(),
                source_line: location.source_line(),
            },
            end:   location.end(),
        })
    }
}

pub(super) fn resolve_to_absolute(
    segments: &[String],
    current_module_path: &[String],
) -> Option<Vec<String>> {
    match PathAnchor::first(segments)? {
        PathAnchor::Crate => Some(segments[1..].to_vec()),
        PathAnchor::Super => {
            let super_count = rust_syntax::leading_super_count(segments);
            if super_count > current_module_path.len() {
                return None;
            }
            let mut absolute =
                current_module_path[..current_module_path.len() - super_count].to_vec();
            absolute.extend(segments[super_count..].iter().cloned());
            Some(absolute)
        },
        PathAnchor::SelfMod | PathAnchor::SelfType | PathAnchor::Name => None,
    }
}

/// `module_resolution` returns `ModuleResolution::Module` for a path resolved through files,
/// inline blocks or re-exports, and `ModuleResolution::NotModule` otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ModuleResolution {
    Module,
    NotModule,
}

/// Classify `absolute_segments` with a new `ModuleResolver`.
/// An empty path returns `ModuleResolution::NotModule` because there is no imported name.
pub(super) fn module_resolution(
    crate_sources: CrateSources<'_>,
    absolute_segments: &[String],
) -> ModuleResolution {
    if absolute_segments.is_empty() {
        return ModuleResolution::NotModule;
    }
    let mut resolver = ModuleResolver::new(crate_sources);
    if resolver.resolve_path(absolute_segments).is_empty() {
        ModuleResolution::NotModule
    } else {
        ModuleResolution::Module
    }
}

/// A crate-relative path to a declared module. The empty path names the crate root.
#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct CanonicalModulePath(pub(super) Vec<String>);

/// One name in the module namespace of `parent`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ModuleBinding {
    parent: CanonicalModulePath,
    name:   String,
}

pub(super) struct ModuleResolver<'a> {
    crate_sources: CrateSources<'a>,
    candidates:    BTreeMap<ModuleBinding, BTreeSet<CanonicalModulePath>>,
}

impl<'a> ModuleResolver<'a> {
    pub(super) const fn new(crate_sources: CrateSources<'a>) -> Self {
        Self {
            crate_sources,
            candidates: BTreeMap::new(),
        }
    }

    /// Resolve `absolute_segments` until the candidate sets reach a fixed point.
    /// A repeat adds a candidate to a finite set, so re-export cycles terminate.
    pub(super) fn resolve_path(
        &mut self,
        absolute_segments: &[String],
    ) -> BTreeSet<CanonicalModulePath> {
        loop {
            let mut pass = ModuleResolutionPass {
                crate_sources:  self.crate_sources,
                candidates:     &mut self.candidates,
                binding_states: BTreeMap::new(),
                progress:       PassProgress::Stable,
            };
            let modules = pass.resolve_path(absolute_segments);
            if pass.progress == PassProgress::Stable {
                return modules;
            }
        }
    }
}

#[derive(PartialEq, Eq)]
enum BindingPassState {
    Resolving,
    ReadWhileResolving,
    Complete,
}

#[derive(PartialEq, Eq)]
enum PassProgress {
    Stable,
    CycleCandidatesGrew,
}

struct ModuleResolutionPass<'sources, 'candidates> {
    crate_sources:  CrateSources<'sources>,
    candidates:     &'candidates mut BTreeMap<ModuleBinding, BTreeSet<CanonicalModulePath>>,
    binding_states: BTreeMap<ModuleBinding, BindingPassState>,
    progress:       PassProgress,
}

impl ModuleResolutionPass<'_, '_> {
    /// Consume each name in `absolute_segments` from the modules that the previous name resolved.
    fn resolve_path(&mut self, absolute_segments: &[String]) -> BTreeSet<CanonicalModulePath> {
        let mut modules = BTreeSet::from([CanonicalModulePath::default()]);
        for name in absolute_segments {
            modules = modules
                .into_iter()
                .flat_map(|parent| {
                    self.resolve_binding(ModuleBinding {
                        parent,
                        name: rust_syntax::unraw_name(name).to_owned(),
                    })
                })
                .collect();
            if modules.is_empty() {
                break;
            }
        }
        modules
    }

    /// Compute `binding` once per pass.
    /// A cycle reads the candidates from earlier passes. If they grow, run another pass.
    fn resolve_binding(&mut self, binding: ModuleBinding) -> BTreeSet<CanonicalModulePath> {
        if let Some(state) = self.binding_states.get_mut(&binding) {
            if *state == BindingPassState::Resolving {
                *state = BindingPassState::ReadWhileResolving;
            }
            return self.candidates.get(&binding).cloned().unwrap_or_default();
        }

        self.binding_states
            .insert(binding.clone(), BindingPassState::Resolving);
        let modules = self.find_modules(&binding);
        let previous_state = self
            .binding_states
            .insert(binding.clone(), BindingPassState::Complete);
        let candidates = self.candidates.entry(binding).or_default();
        let previous_count = candidates.len();
        candidates.extend(modules);
        if previous_state == Some(BindingPassState::ReadWhileResolving)
            && candidates.len() > previous_count
        {
            self.progress = PassProgress::CycleCandidatesGrew;
        }
        candidates.clone()
    }

    /// Find the file mounts, inline modules, and re-export targets for `binding`.
    /// For example, `pub(crate) use self::plane::proof_fixture;` can name an inline module.
    /// Keep every candidate because different configurations can expose different modules.
    fn find_modules(&mut self, binding: &ModuleBinding) -> BTreeSet<CanonicalModulePath> {
        let crate_sources = self.crate_sources;
        let parent = &binding.parent.0;
        let mut child = binding.parent.clone();
        child.0.push(binding.name.clone());

        let module_map = crate_sources.sources.module_map(crate_sources.source_root);
        let mut modules = BTreeSet::new();
        for (file, mount) in module_map.module_ancestors(&child.0) {
            if mount == child.0 {
                modules.insert(child.clone());
                continue;
            }
            let Ok(source) = crate_sources.sources.source(file) else {
                continue;
            };
            if !source.text().contains(binding.name.as_str()) {
                continue;
            }
            let Ok(syntax) = source.syntax() else {
                continue;
            };
            let Some(items) = inline_module_items(&syntax.items, &parent[mount.len()..]) else {
                continue;
            };
            for item in items {
                match item {
                    Item::Mod(declaration) if declaration.ident.unraw() == binding.name => {
                        modules.insert(child.clone());
                    },
                    // A private `use` binds nothing outside its module.
                    Item::Use(item_use) if !matches!(item_use.vis, Visibility::Inherited) => {
                        if let Some(target) = reexport_target(item_use, parent, &binding.name) {
                            modules.extend(self.resolve_path(&target));
                        }
                    },
                    _ => {},
                }
            }
        }
        modules
    }
}

/// The absolute crate path `item_use` binds `name` to, when it binds `name` at
/// all. `module_path` is the module holding the `use`, which anchors `self::`,
/// `super::` and bare-name targets: a bare first segment, as in
/// `pub(crate) use source::run;`, names a child module of `module_path`. An
/// external crate named this way resolves to a path that no crate module mounts.
fn reexport_target(item_use: &ItemUse, module_path: &[String], name: &str) -> Option<Vec<String>> {
    let flattened_import = flatten_use_tree(&item_use.tree)?;
    let bound = flattened_import
        .rename
        .as_ref()
        .unwrap_or(&flattened_import.leaf);
    if rust_syntax::unraw_name(bound) != rust_syntax::unraw_name(name) {
        return None;
    }
    match flattened_import.anchor() {
        PathAnchor::SelfMod => {
            let mut absolute = module_path.to_vec();
            absolute.extend(flattened_import.prefix.iter().skip(1).cloned());
            if !flattened_import.prefix.is_empty() {
                absolute.push(flattened_import.leaf.clone());
            }
            Some(absolute)
        },
        PathAnchor::Name => Some(
            module_path
                .iter()
                .chain(&flattened_import.prefix)
                .chain(std::iter::once(&flattened_import.leaf))
                .cloned()
                .collect(),
        ),
        PathAnchor::Crate | PathAnchor::Super | PathAnchor::SelfType => {
            flattened_import.absolute_path(module_path)
        },
    }
}

fn find_mod_item<'a>(items: &'a [Item], name: &str) -> Option<&'a ItemMod> {
    let name = rust_syntax::unraw_name(name);
    items.iter().find_map(|item| match item {
        Item::Mod(item_mod) if item_mod.ident.unraw() == name => Some(item_mod),
        _ => None,
    })
}

/// `function_definition` returns `FunctionDefinition::Defined` when the module at `module_path`
/// defines a `fn` named `name`, and `FunctionDefinition::NotDefined` for any other item.
/// A `snake_case` name alone does not make a function: a macro can make a `snake_case` trait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FunctionDefinition {
    Defined,
    NotDefined,
}

/// Classifies `name` in the module at `module_path` through `defines_function`, with a fresh
/// cycle check.
pub(super) fn function_definition(
    crate_sources: CrateSources<'_>,
    module_path: &[String],
    name: &str,
) -> FunctionDefinition {
    let mut visited = BTreeSet::new();
    defines_function(crate_sources, module_path, name, &mut visited)
}

/// Read each file that mounts an ancestor of `module_path`, enter its inline `mod` blocks
/// to the module, and look for the `fn` there or behind a `pub` re-export of `name`.
/// `visited` prevents cycles through re-exports.
fn defines_function(
    crate_sources: CrateSources<'_>,
    module_path: &[String],
    name: &str,
    visited: &mut BTreeSet<Vec<String>>,
) -> FunctionDefinition {
    let mut item_path = module_path.to_vec();
    item_path.push(name.to_owned());
    if !visited.insert(item_path) {
        return FunctionDefinition::NotDefined;
    }

    if crate_sources
        .sources
        .module_map(crate_sources.source_root)
        .module_ancestors(module_path)
        .any(|(file, mount)| {
            let Ok(parsed_source) = crate_sources.sources.source(file) else {
                return false;
            };
            if !parsed_source.text().contains(name) {
                return false;
            }
            let Ok(parsed_file) = parsed_source.syntax() else {
                return false;
            };
            inline_module_items(&parsed_file.items, &module_path[mount.len()..]).is_some_and(
                |items| {
                    items_define_function(crate_sources, items, module_path, name, visited)
                        == FunctionDefinition::Defined
                },
            )
        })
    {
        FunctionDefinition::Defined
    } else {
        FunctionDefinition::NotDefined
    }
}

/// The items of the inline module that `segments` names below `items`; an empty `segments`
/// names `items` itself.
fn inline_module_items<'a>(items: &'a [Item], segments: &[String]) -> Option<&'a [Item]> {
    segments.iter().try_fold(items, |items, segment| {
        find_mod_item(items, segment)
            .and_then(|item_mod| item_mod.content.as_ref())
            .map(|(_, content)| content.as_slice())
    })
}

fn items_define_function(
    crate_sources: CrateSources<'_>,
    items: &[Item],
    module_path: &[String],
    name: &str,
    visited: &mut BTreeSet<Vec<String>>,
) -> FunctionDefinition {
    if items.iter().any(|item| match item {
        Item::Fn(item_fn) => item_fn.sig.ident == name,
        Item::Use(item_use) if !matches!(item_use.vis, Visibility::Inherited) => {
            reexport_target(item_use, module_path, name).is_some_and(|target| {
                target.split_last().is_some_and(|(leaf, target_module)| {
                    defines_function(crate_sources, target_module, leaf, visited)
                        == FunctionDefinition::Defined
                })
            })
        },
        _ => false,
    }) {
        FunctionDefinition::Defined
    } else {
        FunctionDefinition::NotDefined
    }
}

pub(super) fn shorten_module_path(
    current_module_path: &[String],
    module_segments: &[String],
) -> Vec<String> {
    match PathAnchor::first(module_segments) {
        Some(PathAnchor::Super) | None => return module_segments.to_vec(),
        Some(PathAnchor::Crate) => {},
        Some(PathAnchor::SelfMod | PathAnchor::SelfType | PathAnchor::Name) => {
            return module_segments.to_vec();
        },
    }

    let target = &module_segments[1..];
    if target.is_empty() {
        return module_segments.to_vec();
    }

    let common = common_prefix_len(current_module_path, target);
    if common == 0 {
        return module_segments.to_vec();
    }

    let up_count = current_module_path.len().saturating_sub(common);
    if up_count > 1 {
        return module_segments.to_vec();
    }

    let mut relative = Vec::new();
    if up_count == 1 {
        relative.push("super".to_string());
    }
    relative.extend(target[common..].iter().cloned());

    if relative.is_empty() || relative == module_segments[1..] {
        return module_segments.to_vec();
    }

    relative
}

pub(super) fn common_prefix_len(left: &[String], right: &[String]) -> usize {
    left.iter()
        .zip(right.iter())
        .take_while(|(left, right)| left == right)
        .count()
}

pub(super) fn flatten_use_tree(use_tree: &UseTree) -> Option<FlattenedImport> {
    let mut segments = Vec::new();
    let mut use_tree = use_tree;
    loop {
        match use_tree {
            UseTree::Path(path) => {
                segments.push(path.ident.to_string());
                use_tree = &path.tree;
            },
            UseTree::Name(name) => {
                break Some(FlattenedImport {
                    prefix: segments,
                    leaf:   name.ident.to_string(),
                    rename: None,
                });
            },
            UseTree::Rename(rename_tree) => {
                break Some(FlattenedImport {
                    prefix: segments,
                    leaf:   rename_tree.ident.to_string(),
                    rename: Some(rename_tree.rename.to_string()),
                });
            },
            UseTree::Group(_) | UseTree::Glob(_) => break None,
        }
    }
}

/// `import_name_case` uses `ImportNameCase::SnakeCase` and `ImportNameCase::NotSnakeCase`
/// for the shared ASCII spelling rule for function and module import names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ImportNameCase {
    SnakeCase,
    NotSnakeCase,
}

/// Returns `ImportNameCase::SnakeCase` when `name` passes the shared ASCII spelling rule,
/// and `ImportNameCase::NotSnakeCase` otherwise.
pub(super) fn import_name_case(name: &str) -> ImportNameCase {
    let Some(first) = name.chars().next() else {
        return ImportNameCase::NotSnakeCase;
    };
    if !first.is_ascii_lowercase() && first != '_' {
        return ImportNameCase::NotSnakeCase;
    }
    if name.chars().all(|character| {
        character.is_ascii_uppercase() || character == '_' || character.is_ascii_digit()
    }) {
        return ImportNameCase::NotSnakeCase;
    }
    if name.chars().all(|character| {
        character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_'
    }) {
        ImportNameCase::SnakeCase
    } else {
        ImportNameCase::NotSnakeCase
    }
}

pub(super) fn offset<'a>(
    source: &ImportSource<'a>,
    position: LineColumn,
) -> Result<SourcePosition<'a>> {
    Ok(SourceSpan::new(source, position, position)?.start)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fmt::Write;
    use std::time::Duration;
    use std::time::Instant;

    use proc_macro2::LineColumn;
    use syn::ItemUse;

    use super::ImportNameCase;
    use super::import_name_case;
    use super::shorten_module_path;

    #[test]
    fn path_mounted_import_resolution_uses_declared_module_paths() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        for (file, text) in [
            ("src/lib.rs", "mod propagation;"),
            (
                "src/propagation.rs",
                "#[path = \"../tests/roles/mod.rs\"] mod phase68_tests;",
            ),
            ("tests/roles/mod.rs", "pub(crate) mod support;"),
            (
                "tests/roles/support.rs",
                "pub(crate) fn value() -> usize { 7 }",
            ),
        ] {
            let file = dir.path().join(file);
            std::fs::create_dir_all(
                file.parent()
                    .ok_or_else(|| anyhow::anyhow!("source directory"))?,
            )?;
            std::fs::write(file, text)?;
        }
        let sources = crate::rust_syntax::ParsedSources::default();
        let source_root = dir.path().join("src");
        let map = sources.module_map(&source_root);
        let mounted = vec!["propagation".to_string(), "phase68_tests".to_string()];
        assert_eq!(
            map.file_module_path(&source_root, &dir.path().join("tests/roles/mod.rs")),
            Some(crate::rust_syntax::FileModulePath::Known(mounted.clone())),
        );
        let mut child = mounted.clone();
        child.push("support".to_string());
        assert_eq!(
            map.file_module_path(&source_root, &dir.path().join("tests/roles/support.rs")),
            Some(crate::rust_syntax::FileModulePath::Known(child.clone())),
        );
        let crate_sources = super::CrateSources {
            source_root: &source_root,
            sources:     &sources,
        };
        assert_eq!(
            super::module_resolution(crate_sources, &mounted),
            super::ModuleResolution::Module
        );
        assert_eq!(
            super::module_resolution(crate_sources, &child),
            super::ModuleResolution::Module
        );
        child.push("value".to_string());
        assert_eq!(
            super::module_resolution(crate_sources, &child),
            super::ModuleResolution::NotModule
        );
        Ok(())
    }

    #[test]
    fn module_resolution_prefers_files_then_directory_modules_then_inline() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir(dir.path().join("child"))?;
        std::fs::write(
            dir.path().join("lib.rs"),
            "mod child; mod inline { pub mod leaf {} }",
        )?;
        std::fs::write(dir.path().join("child.rs"), "")?;
        std::fs::write(dir.path().join("child/mod.rs"), "pub mod leaf {}")?;
        let sources = crate::rust_syntax::ParsedSources::default();
        let crate_sources = super::CrateSources {
            source_root: dir.path(),
            sources:     &sources,
        };
        let child = ["child".to_string(), "leaf".to_string()];
        assert_eq!(
            super::module_resolution(crate_sources, &child),
            super::ModuleResolution::NotModule
        );
        std::fs::remove_file(dir.path().join("child.rs"))?;
        let sources = crate::rust_syntax::ParsedSources::default();
        let crate_sources = super::CrateSources {
            source_root: dir.path(),
            sources:     &sources,
        };
        assert_eq!(
            super::module_resolution(crate_sources, &child),
            super::ModuleResolution::Module
        );
        assert_eq!(
            super::module_resolution(crate_sources, &["inline".to_string(), "leaf".to_string()]),
            super::ModuleResolution::Module
        );
        Ok(())
    }

    #[test]
    fn module_resolution_distinguishes_a_function_from_its_module() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir(dir.path().join("git"))?;
        std::fs::create_dir(dir.path().join("outer"))?;
        for (file, source) in [
            (
                "lib.rs",
                "mod git; mod actual;
                 pub(crate) use self::actual as alias;
                 pub fn check() { crate::alias::route::run(); }
                 #[cfg(unix)]
                 mod native;
                 #[cfg(unix)]
                 pub(crate) use self::native as portable;
                 #[cfg(not(unix))]
                 mod portable;
                 #[cfg(not(unix))]
                 pub(crate) use self::portable as native;
                 mod r#outer { pub mod leaf; pub mod r#inner {} }
                 pub(crate) use self::actual as r#raw_alias;
                 pub(crate) use self::outer::r#inner;",
            ),
            ("outer/leaf.rs", "pub fn run() {}"),
            (
                "actual.rs",
                "pub(crate) mod branch { pub(crate) mod worker { pub(crate) fn run() {} } }
                 pub(crate) use crate::alias::branch::worker as route;",
            ),
            (
                "native.rs",
                "pub(crate) mod child {}
                 pub(crate) use crate::portable::child as route;",
            ),
            ("portable.rs", ""),
            (
                "git/mod.rs",
                "mod reachability; mod paths;
                 pub(crate) use reachability::reachability;
                 pub(crate) use reachability::Reachability;
                 #[cfg(not(unix))]
                 pub(crate) use reachability::empty_details as reachability_details;
                 #[cfg(unix)]
                 pub(crate) use reachability::details as reachability_details;
                 pub(crate) use self::reachability_details as details_alias;",
            ),
            (
                "git/reachability.rs",
                "pub(crate) enum Reachability { Reachable }
                 pub(crate) fn reachability() -> Reachability { Reachability::Reachable }
                 pub(crate) mod empty_details {}
                 pub(crate) mod details { pub(crate) mod child {} }",
            ),
            (
                "git/paths.rs",
                "use super::reachability::Reachability;
                 use super::reachability::reachability;
                 fn check() -> Reachability { reachability() }",
            ),
        ] {
            std::fs::write(dir.path().join(file), source)?;
        }
        let sources = crate::rust_syntax::ParsedSources::default();
        let crate_sources = super::CrateSources {
            source_root: dir.path(),
            sources:     &sources,
        };
        for (path, expected) in [
            ("git::reachability", super::ModuleResolution::Module),
            (
                "git::reachability::Reachability",
                super::ModuleResolution::NotModule,
            ),
            (
                "git::reachability::reachability",
                super::ModuleResolution::NotModule,
            ),
            ("git::details_alias::child", super::ModuleResolution::Module),
            ("alias::route", super::ModuleResolution::Module),
            ("native::route", super::ModuleResolution::Module),
        ] {
            let segments = path.split("::").map(str::to_string).collect::<Vec<_>>();
            assert_eq!(
                super::module_resolution(crate_sources, &segments),
                expected,
                "{path}"
            );
        }
        assert_raw_identifier_modules(crate_sources);
        Ok(())
    }

    fn assert_raw_identifier_modules(crate_sources: super::CrateSources<'_>) {
        let raw_identifier_paths = [
            "outer::leaf",
            "r#outer::r#leaf",
            "raw_alias::branch",
            "inner",
        ];
        let resolutions = raw_identifier_paths.map(|path| {
            let segments = path.split("::").map(str::to_string).collect::<Vec<_>>();
            super::module_resolution(crate_sources, &segments)
        });
        assert_eq!(
            resolutions,
            [super::ModuleResolution::Module; 4],
            "{raw_identifier_paths:?}"
        );
    }

    #[test]
    fn module_resolution_handles_chained_reexports() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut root = String::from("mod actual; pub(crate) use self::actual as a0;\n");
        let link_count = 20;
        for link in 1..=link_count {
            writeln!(root, "pub(crate) use a{}::link as a{link};", link - 1)?;
        }
        root.push_str(
            "#[cfg(unix)] pub(crate) use self::c1 as c0;
             #[cfg(not(unix))] pub(crate) use self::actual as c0;\n",
        );
        for link in 1..link_count {
            let next = link + 1;
            writeln!(
                root,
                "#[cfg(unix)] pub(crate) use self::c{next} as c{link};
                 #[cfg(not(unix))] pub(crate) use self::c{next} as c{link};"
            )?;
        }
        writeln!(
            root,
            "#[cfg(unix)] pub(crate) use self::actual as c{link_count};
             #[cfg(not(unix))] pub(crate) use self::c0 as c{link_count};"
        )?;
        std::fs::write(dir.path().join("lib.rs"), root)?;
        std::fs::write(
            dir.path().join("actual.rs"),
            "pub(crate) use crate::actual as link; pub(crate) mod leaf {}",
        )?;
        let sources = crate::rust_syntax::ParsedSources::default();
        let crate_sources = super::CrateSources {
            source_root: dir.path(),
            sources:     &sources,
        };
        for path in [
            vec![format!("a{link_count}"), "leaf".to_owned()],
            vec!["c0".to_owned()],
        ] {
            let started = Instant::now();
            let resolution = super::module_resolution(crate_sources, &path);
            let elapsed = started.elapsed();
            assert_eq!(resolution, super::ModuleResolution::Module, "{path:?}");
            assert!(
                elapsed < Duration::from_secs(1),
                "alias resolution took {elapsed:?} for {path:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn module_resolution_is_independent_of_lookup_order() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(
            dir.path().join("lib.rs"),
            "mod first { pub mod child {} }
             mod second { pub mod child {} }
             #[cfg(unix)] pub(crate) use self::first as a;
             #[cfg(unix)] pub(crate) use self::a as b;
             #[cfg(not(unix))] pub(crate) use self::b::child as a;
             #[cfg(not(unix))] pub(crate) use self::second as b;",
        )?;
        let sources = crate::rust_syntax::ParsedSources::default();
        let crate_sources = super::CrateSources {
            source_root: dir.path(),
            sources:     &sources,
        };
        let candidates = |names: &[&str]| {
            let mut resolver = super::ModuleResolver::new(crate_sources);
            let mut modules = BTreeSet::new();
            for name in names {
                modules = resolver.resolve_path(&[(*name).to_owned()]);
            }
            modules.into_iter().map(|path| path.0).collect::<Vec<_>>()
        };
        let a_first = candidates(&["a", "b", "a"]);
        let b_first = candidates(&["b", "a"]);
        assert_eq!(a_first, b_first);
        assert!(a_first.contains(&["first".to_owned(), "child".to_owned()].to_vec()));
        Ok(())
    }

    #[test]
    fn shorten_super_returns_for_sibling() {
        let current = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let module = vec![
            "crate".to_string(),
            "a".to_string(),
            "b".to_string(),
            "sib".to_string(),
        ];
        assert_eq!(shorten_module_path(&current, &module), vec!["super", "sib"]);
    }

    #[test]
    fn shorten_to_bare_super_when_target_is_parent() {
        // current_module_path = a::b::c (file is a/b/c.rs)
        // target module = a::b (the file's own parent)
        // shortening collapses to bare ["super"] — the caller treats this as the
        // parent-module case and rewrites calls to `super::fn(...)` with no `use`.
        let current = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let module = vec!["crate".to_string(), "a".to_string(), "b".to_string()];
        assert_eq!(shorten_module_path(&current, &module), vec!["super"]);
    }

    #[test]
    fn shorten_keeps_absolute_when_no_common_prefix() {
        let current = vec!["a".to_string(), "b".to_string()];
        let module = vec!["crate".to_string(), "x".to_string(), "y".to_string()];
        assert_eq!(
            shorten_module_path(&current, &module),
            vec!["crate", "x", "y"]
        );
    }

    #[test]
    fn snake_case_detects_functions() {
        assert_eq!(import_name_case("do_thing"), ImportNameCase::SnakeCase);
        assert_eq!(import_name_case("func_a"), ImportNameCase::SnakeCase);
        assert_eq!(import_name_case("process_data"), ImportNameCase::SnakeCase);
        assert_eq!(import_name_case("a"), ImportNameCase::SnakeCase);
    }

    #[test]
    fn snake_case_rejects_types() {
        assert_eq!(import_name_case("MyType"), ImportNameCase::NotSnakeCase);
        assert_eq!(import_name_case("Thing"), ImportNameCase::NotSnakeCase);
        assert_eq!(
            import_name_case("PublicContainer"),
            ImportNameCase::NotSnakeCase
        );
    }

    #[test]
    fn snake_case_rejects_constants() {
        assert_eq!(import_name_case("MAX_SIZE"), ImportNameCase::NotSnakeCase);
        assert_eq!(
            import_name_case("DEFAULT_PORT"),
            ImportNameCase::NotSnakeCase
        );
    }

    #[test]
    fn snake_case_rejects_empty() {
        assert_eq!(import_name_case(""), ImportNameCase::NotSnakeCase);
    }
    #[test]
    fn checked_positions_reject_missing_coordinates_and_preserve_byte_boundaries()
    -> anyhow::Result<()> {
        let text = "// é\nα::run();\n";
        let source = crate::fixes::imports::ImportSource::new(text);
        let at = |line, column| LineColumn { line, column };
        for position in [at(0, 0), at(4, 0), at(1, 5), at(2, 10)] {
            assert!(super::offset(&source, position).is_err());
        }
        let position = super::offset(&source, at(2, 3))?;
        assert_eq!(position.byte(), "// é\nα::".len());
        assert_eq!(position.source_line(), "α::run();");
        let final_line = super::offset(&source, at(3, 0))?;
        assert_eq!(final_line.byte(), text.len());
        assert_eq!(final_line.source_line(), "");
        assert!(super::SourceSpan::new(&source, at(2, 4), at(2, 3)).is_err());
        Ok(())
    }

    #[test]
    fn flattened_path_anchors_match_absolute_and_reexport_resolution() -> anyhow::Result<()> {
        let current = ["a", "b", "c"].map(str::to_string);
        for (path, absolute, reexport) in [
            ("super::super", Some(vec!["a"]), Some(vec!["a"])),
            ("super::super::super", Some(vec![]), Some(vec![])),
            ("super::super::super::super", None, None),
            (
                "super::named_leaf",
                Some(vec!["a", "b", "named_leaf"]),
                Some(vec!["a", "b", "named_leaf"]),
            ),
            ("super", Some(vec!["a", "b"]), Some(vec!["a", "b"])),
            ("crate", Some(vec![]), Some(vec![])),
            (
                "crate::named_leaf",
                Some(vec!["named_leaf"]),
                Some(vec!["named_leaf"]),
            ),
            ("self", None, Some(vec!["a", "b", "c"])),
            (
                "self::named_leaf",
                None,
                Some(vec!["a", "b", "c", "named_leaf"]),
            ),
            ("external", None, Some(vec!["a", "b", "c", "external"])),
            (
                "external::named_leaf",
                None,
                Some(vec!["a", "b", "c", "external", "named_leaf"]),
            ),
        ] {
            let item: ItemUse = syn::parse_str(&format!("pub use {path} as ancestor;"))?;
            let flat = super::flatten_use_tree(&item.tree)
                .ok_or_else(|| anyhow::anyhow!("expected a leaf import"))?;
            let owned = |segments: Vec<&str>| segments.into_iter().map(str::to_string).collect();
            assert_eq!(flat.absolute_path(&current), absolute.map(owned), "{path}");
            assert_eq!(
                super::reexport_target(&item, &current, "ancestor"),
                reexport.map(owned),
                "{path}",
            );
            assert_eq!(super::reexport_target(&item, &current, "unbound"), None);
        }
        Ok(())
    }

    #[test]
    fn flattened_imports_always_carry_the_leaf_separately() -> anyhow::Result<()> {
        for (text, prefix, leaf, rename) in [
            ("use run;", Vec::new(), "run", None),
            ("use crate::util::run;", vec!["crate", "util"], "run", None),
            (
                "use self::run as execute;",
                vec!["self"],
                "run",
                Some("execute"),
            ),
        ] {
            let item: ItemUse = syn::parse_str(text)?;
            let flat = super::flatten_use_tree(&item.tree)
                .ok_or_else(|| anyhow::anyhow!("expected a leaf import"))?;
            assert_eq!(flat.prefix, prefix);
            assert_eq!(flat.leaf, leaf);
            assert_eq!(flat.rename.as_deref(), rename);
        }
        let item: ItemUse = syn::parse_str("pub use self::run as execute;")?;
        assert_eq!(
            super::reexport_target(&item, &["util".to_string()], "execute"),
            Some(vec!["util".to_string(), "run".to_string()]),
        );
        for text in ["use crate::util::*;", "use crate::util::{run, stop};"] {
            let item: ItemUse = syn::parse_str(text)?;
            assert!(super::flatten_use_tree(&item.tree).is_none());
        }
        Ok(())
    }
}
