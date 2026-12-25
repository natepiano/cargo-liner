use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;

use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;
use syn::Block;
use syn::Expr;
use syn::Item;
use syn::ItemMod;
use syn::Lit;
use syn::LitStr;
use syn::Macro;
use syn::Meta;
use syn::Token;
use syn::ext::IdentExt;
use syn::parse::ParseStream;
use syn::visit;
use syn::visit::Visit;

use super::AttributeBuildGate;
use super::AttributeTestGate;
use super::ParsedSources;
use super::SourcePathKey;
use super::attribute_build_gate;
use super::attribute_test_gate;
use super::cfg_predicate::PredicateValue;
use super::file_module_path;
use super::parse_cfg_attr;
use super::source_path_key::SourcePathKeys;

/// Where a source file sits in its crate's module tree.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FileModulePath {
    /// The file is declared once, at this module path.
    Known(Vec<String>),
    /// `#[path]` attached the file to more than one parent, so `super` names a
    /// different module in each copy. No suggestion written relative to the
    /// current module is correct for all of them.
    SeveralParents,
}

/// The directories a `mod` declaration resolves its file against.
///
/// The two differ: a `#[path]` written at the top level of a source file is
/// relative to the directory holding that file, while a plain `mod name;` is
/// relative to the module's own directory — the same directory for `mod.rs`,
/// `lib.rs`, and `main.rs`, but `<dir>/<stem>` for every other file.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ModuleDirectories {
    file:   PathBuf,
    module: PathBuf,
}

enum ModulePathAttribute {
    Direct(String),
    /// The attributes of a `cfg_attr` whose predicate is true in every build.
    Applied(Vec<Self>),
    /// The attributes of every other `cfg_attr`. A path that no build applies stays a
    /// candidate, so the names in its file keep the visibility that they need.
    Conditional(Vec<Self>),
    Ignored,
}

impl From<&Meta> for ModulePathAttribute {
    fn from(meta: &Meta) -> Self {
        match meta {
            Meta::NameValue(value) => {
                if value
                    .path
                    .get_ident()
                    .is_some_and(|ident| ident.unraw() == "path")
                {
                    path_from_meta(meta).map_or(Self::Ignored, Self::Direct)
                } else {
                    Self::Ignored
                }
            },
            Meta::List(list) => {
                if list
                    .path
                    .get_ident()
                    .is_some_and(|ident| ident.unraw() == "cfg_attr")
                {
                    parse_cfg_attr(list).map_or(Self::Ignored, |(predicate, attributes)| {
                        let attributes = attributes.iter().map(Self::from).collect();
                        match predicate.value() {
                            PredicateValue::Always => Self::Applied(attributes),
                            PredicateValue::Never | PredicateValue::Varies => {
                                Self::Conditional(attributes)
                            },
                        }
                    })
                } else {
                    Self::Ignored
                }
            },
            Meta::Path(_) => Self::Ignored,
        }
    }
}

impl ModulePathAttribute {
    fn collect_mounts(self, direct: &mut Vec<String>, conditional: &mut Vec<String>) {
        match self {
            Self::Direct(path) => direct.push(path),
            Self::Applied(attributes) => {
                for attribute in attributes {
                    attribute.collect_mounts(direct, conditional);
                }
            },
            Self::Conditional(_) => self.collect_paths(conditional),
            Self::Ignored => {},
        }
    }

    fn collect_paths(self, paths: &mut Vec<String>) {
        match self {
            Self::Direct(path) => paths.push(path),
            Self::Applied(attributes) | Self::Conditional(attributes) => {
                for attribute in attributes {
                    attribute.collect_paths(paths);
                }
            },
            Self::Ignored => {},
        }
    }
}

enum ModuleMountPaths {
    Default {
        conditional: Vec<String>,
    },
    Explicit {
        direct:      Vec<String>,
        conditional: Vec<String>,
    },
}

impl From<&ItemMod> for ModuleMountPaths {
    fn from(declaration: &ItemMod) -> Self {
        let mut direct = Vec::new();
        let mut conditional = Vec::new();
        for attribute in &declaration.attrs {
            ModulePathAttribute::from(&attribute.meta)
                .collect_mounts(&mut direct, &mut conditional);
        }
        if direct.is_empty() {
            Self::Default { conditional }
        } else {
            Self::Explicit {
                direct,
                conditional,
            }
        }
    }
}

impl ModuleDirectories {
    /// The bases a `mod` written at the top level of `source_file` resolves against.
    pub(crate) fn for_file(source_file: &Path) -> Self {
        let directory = source_file
            .parent()
            .map_or_else(PathBuf::new, Path::to_path_buf);
        let module = match source_file.file_name().and_then(OsStr::to_str) {
            Some("mod.rs" | "lib.rs" | "main.rs") => directory.clone(),
            _ => source_file.with_extension(""),
        };
        Self {
            file: directory,
            module,
        }
    }

    /// The bases a `mod` written at the top level of crate root `crate_root`
    /// resolves against.
    ///
    /// Both are the root file's directory, whatever the file is named: rustc
    /// resolves `mod helper;` in `src/bin/tool.rs` to `src/bin/helper.rs`, as
    /// it would from a `mod.rs`.
    fn for_crate_root(crate_root: &Path) -> Self {
        let directory = crate_root
            .parent()
            .map_or_else(PathBuf::new, Path::to_path_buf);
        Self {
            file:   directory.clone(),
            module: directory,
        }
    }

    /// The bases a child declaration inside an inline module resolves against.
    ///
    /// An inline module's own `#[path]` replaces its directory. Paths
    /// whose predicate is not true in every build retain every candidate.
    pub(crate) fn inside_inline_module(&self, declaration: &ItemMod) -> Vec<Self> {
        let (mut directories, conditional) = match ModuleMountPaths::from(declaration) {
            ModuleMountPaths::Default { conditional } => {
                let module = self.module.join(declaration.ident.unraw().to_string());
                (
                    vec![Self {
                        file: module.clone(),
                        module,
                    }],
                    conditional,
                )
            },
            ModuleMountPaths::Explicit {
                direct,
                conditional,
            } => (
                direct.iter().map(|path| self.inline_path(path)).collect(),
                conditional,
            ),
        };
        for path in conditional {
            let directory = self.inline_path(&path);
            if !directories.contains(&directory) {
                directories.push(directory);
            }
        }
        directories
    }

    fn inline_path(&self, path: &str) -> Self {
        let module = self.file.join(path);
        Self {
            file: module.clone(),
            module,
        }
    }

    /// Files that `declaration` can name, with explicit paths first.
    /// The default prefers an existing sibling file over a directory module.
    /// A `cfg_attr` whose predicate is not true in every build retains every candidate.
    /// The caller discards files that do not exist.
    pub(crate) fn declared_module_files(&self, declaration: &ItemMod) -> Vec<PathBuf> {
        let module_name = declaration.ident.unraw().to_string();
        let (mut candidates, conditional) = match ModuleMountPaths::from(declaration) {
            ModuleMountPaths::Default { conditional } => {
                let file = self.module.join(format!("{module_name}.rs"));
                let candidates = if file.is_file() {
                    vec![file]
                } else {
                    vec![file, self.module.join(module_name).join("mod.rs")]
                };
                (candidates, conditional)
            },
            ModuleMountPaths::Explicit {
                direct,
                conditional,
            } => (
                direct.iter().map(|path| self.file.join(path)).collect(),
                conditional,
            ),
        };
        for path in conditional {
            let candidate = self.file.join(path);
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
        candidates
    }
}

/// The module path each source file of a crate occupies, resolved by walking
/// `mod` declarations from the crate roots.
///
/// Directory layout is only the default. `#[path]` attaches a module to a file
/// anywhere on disk, so `src/stream/macos.rs` reached as
/// `#[path = "../stream/macos.rs"] mod camera_stream;` from `src/platform/mod.rs`
/// is `crate::platform::camera_stream` and not `crate::stream::macos`. A
/// suggestion written in terms of `super` or of a crate-absolute path is only
/// correct against the module path the file really occupies; derived from the
/// layout instead, it names a module that does not exist and the crate stops
/// compiling.
pub(crate) struct ModuleMap {
    path_keys:    Rc<SourcePathKeys>,
    declarations: FxHashMap<SourcePathKey, FileDeclaration>,
}

impl ModuleMap {
    /// Files syntax can reach from the package's targets. This owns both the
    /// module walk and possible include edges, regardless of their macro prefix.
    /// An unresolved include or block-local module leaves reach unknown.
    pub(crate) fn reachable_sources(
        roots: impl IntoIterator<Item = PathBuf>,
        sources: &ParsedSources,
    ) -> Result<BTreeSet<PathBuf>> {
        let mut pending: Vec<_> = roots.into_iter().collect();
        let mut reached = BTreeSet::new();
        let mut visited = BTreeSet::new();
        while let Some(root) = pending.pop() {
            let modules = Self::for_crate_root(&root, sources);
            for (file, _) in modules.declared_files() {
                let key = sources.path_key(file);
                let parent = file.parent().context("included source has no directory")?;
                if !visited.insert((key.clone(), sources.path_key(parent))) {
                    continue;
                }
                reached.insert(key.into_path_buf());
                let source = sources.source(file)?;
                let mut includes = SourceReachEdges::default();
                includes.visit_file(source.syntax()?);
                for include in includes.targets {
                    let literal = match include {
                        SourceReachEdge::LiteralInclude(literal) => literal,
                        SourceReachEdge::Unresolved => {
                            bail!("include target is not a literal path")
                        },
                        SourceReachEdge::UnplacedModule => {
                            bail!("block-local module has no placeable mount")
                        },
                    };
                    pending.push(parent.join(literal));
                }
            }
        }
        Ok(reached)
    }

    /// Resolve every file reachable from a crate root under `source_root`,
    /// reading each through `sources`. Callers ask
    /// [`ParsedSources::module_map`], which resolves each source root once.
    pub(super) fn resolve(source_root: &Path, sources: &ParsedSources) -> Self {
        Self::for_crate_roots(&crate_root_files(source_root), sources)
    }

    /// Merge each target's mount chains before deciding whether a file has a
    /// single module path suitable for relative rewrites.
    pub(super) fn for_crate_roots(crate_roots: &[PathBuf], sources: &ParsedSources) -> Self {
        let mut merged = Self {
            path_keys:    Rc::clone(&sources.path_keys),
            declarations: FxHashMap::default(),
        };
        for (crate_root_id, crate_root) in crate_roots.iter().enumerate() {
            merged.absorb(Self::walk_crate_root(crate_root, crate_root_id, sources));
        }
        merged
    }

    /// Resolve every file reachable from the one crate root `crate_root`,
    /// which may sit anywhere: `src/lib.rs`, `src/bin/tool.rs`, `tests/it.rs`.
    pub(crate) fn for_crate_root(crate_root: &Path, sources: &ParsedSources) -> Self {
        Self::walk_crate_root(crate_root, 0, sources)
    }

    fn walk_crate_root(crate_root: &Path, crate_root_id: usize, sources: &ParsedSources) -> Self {
        let mut walk = ModuleWalk {
            sources,
            crate_root_id,
            declarations: FxHashMap::default(),
            visiting: FxHashSet::default(),
        };
        let root = Declared {
            module_path:  Vec::new(),
            module_reach: ModuleReach::Built(DeclaredBuilds::AllBuilds),
        };
        walk.declare(crate_root, &root);
        walk.walk_file(
            crate_root,
            &root,
            &ModuleDirectories::for_crate_root(crate_root),
        );
        Self {
            path_keys:    Rc::clone(&sources.path_keys),
            declarations: walk.declarations,
        }
    }

    fn absorb(&mut self, other_module_map: Self) {
        for (file, file_declaration) in other_module_map.declarations {
            self.declarations
                .entry(file)
                .or_insert(FileDeclaration::SwitchedOff)
                .merge(file_declaration);
        }
    }

    /// The files that a build compiles, without each `FileDeclaration::SwitchedOff` file.
    fn built_files(&self) -> impl Iterator<Item = (&SourcePathKey, &DeclaredFile)> {
        self.declarations
            .iter()
            .filter_map(|(file, file_declaration)| Some((file, file_declaration.built()?)))
    }

    fn built_file(&self, file: &SourcePathKey) -> Option<&DeclaredFile> {
        self.declarations.get(file).and_then(FileDeclaration::built)
    }

    /// The module path suggestions in `file` may be written against.
    ///
    /// `None` means no single module path describes the file, so no suggestion
    /// relative to the current module is correct for every copy of it. A file
    /// that no build compiles is also `None`.
    pub(crate) fn scannable_module_path(
        &self,
        source_root: &Path,
        file: &Path,
    ) -> Result<Option<Vec<String>>> {
        if self.is_switched_off(file) {
            return Ok(None);
        }
        match self
            .file_module_path(source_root, file)
            .with_context(|| format!("failed to determine module path for {}", file.display()))?
        {
            FileModulePath::Known(module_path) => Ok(Some(module_path)),
            FileModulePath::SeveralParents => Ok(None),
        }
    }

    /// Declared paths retain the directories used by relative source resolution.
    pub(crate) fn declared_files(&self) -> impl Iterator<Item = (&Path, FileModulePath)> {
        self.built_files().flat_map(|(_, declared)| {
            declared
                .paths
                .iter()
                .map(|path| (path.as_path(), declared.mounts.module_path()))
        })
    }

    /// Files that declare an ancestor of `module_path`, with each declared mount.
    pub(crate) fn module_ancestors<'a>(
        &'a self,
        module_path: &'a [String],
    ) -> impl Iterator<Item = (&'a Path, &'a [String])> {
        self.matching_ancestors(module_path, |_| true)
    }

    /// Find ancestors in the one crate that declares `file`.
    /// A shared source file has no single crate root for name resolution.
    pub(crate) fn module_ancestors_in_owning_crate<'a>(
        &'a self,
        file: &Path,
        module_path: &'a [String],
    ) -> impl Iterator<Item = (&'a Path, &'a [String])> {
        let crate_root = self
            .built_file(&self.path_keys.key(file))
            .and_then(|declared| declared.mounts.unique_crate_root());
        self.matching_ancestors(module_path, move |mount| {
            crate_root.is_some_and(|id| mount.crate_roots.contains(&id))
        })
    }

    fn matching_ancestors<'a>(
        &'a self,
        module_path: &'a [String],
        includes: impl Fn(&DeclaredMount) -> bool + Copy + 'a,
    ) -> impl Iterator<Item = (&'a Path, &'a [String])> {
        self.built_files().flat_map(move |(file, declared)| {
            declared
                .mounts
                .iter()
                .filter(move |mount| module_path.starts_with(&mount.module_path) && includes(mount))
                .map(move |mount| (file.as_path(), mount.module_path.as_slice()))
        })
    }

    /// Whether every `mod` declaration chain reaching `file` carries
    /// `#[cfg(test)]` on the file's own declaration or an ancestor's, so the
    /// file compiles only under test. `false` for a file no chain declares.
    pub(crate) fn is_test_only(&self, file: &Path) -> bool {
        let file = self.path_keys.key(file);
        self.built_file(&file)
            .is_some_and(|declared| matches!(declared.builds, DeclaredBuilds::TestOnly))
    }

    /// Whether module declarations name `file`, but a constant false `cfg` such as
    /// `#[cfg(false)]` stops every one of them. No build compiles the file.
    /// `false` for a file no chain declares.
    pub(crate) fn is_switched_off(&self, file: &Path) -> bool {
        let file = self.path_keys.key(file);
        matches!(
            self.declarations.get(&file),
            Some(FileDeclaration::SwitchedOff)
        )
    }

    /// The module path `file` occupies.
    ///
    /// A file no crate root declares falls back to its directory layout, which
    /// keeps coverage over files this walk cannot reach — one behind a target
    /// declared with a manifest `path`, or one no `mod` declares at all.
    /// `None` means `file` lies outside `source_root`, where even the layout
    /// says nothing.
    pub(crate) fn file_module_path(
        &self,
        source_root: &Path,
        file: &Path,
    ) -> Option<FileModulePath> {
        let file = self.path_keys.key(file);
        self.built_file(&file)
            .map(|declared| declared.mounts.module_path())
            .or_else(|| {
                file_module_path(self.path_keys.key(source_root).as_path(), file.as_path())
                    .map(FileModulePath::Known)
            })
    }
}

struct DeclaredMount {
    module_path: Vec<String>,
    crate_roots: BTreeSet<usize>,
}

impl DeclaredMount {
    fn new(module_path: Vec<String>, crate_root_id: usize) -> Self {
        Self {
            module_path,
            crate_roots: BTreeSet::from([crate_root_id]),
        }
    }
}

/// A declared file always has a first mount, so it cannot disappear from iteration or
/// fall back to its directory layout because its declaration entry was empty.
struct DeclaredMounts {
    first:      DeclaredMount,
    additional: Vec<DeclaredMount>,
}

impl DeclaredMounts {
    fn insert(&mut self, mount: DeclaredMount) {
        if let Some(existing) = std::iter::once(&mut self.first)
            .chain(&mut self.additional)
            .find(|existing| existing.module_path == mount.module_path)
        {
            existing.crate_roots.extend(mount.crate_roots);
        } else {
            self.additional.push(mount);
        }
    }

    fn iter(&self) -> impl Iterator<Item = &DeclaredMount> {
        std::iter::once(&self.first).chain(&self.additional)
    }

    fn unique_crate_root(&self) -> Option<usize> {
        if !self.additional.is_empty() || self.first.crate_roots.len() != 1 {
            return None;
        }
        self.first.crate_roots.first().copied()
    }

    fn module_path(&self) -> FileModulePath {
        if self.additional.is_empty() {
            FileModulePath::Known(self.first.module_path.clone())
        } else {
            FileModulePath::SeveralParents
        }
    }
}

/// Build reach belongs to a declared file, never to an independent membership set.
/// A file is test-only only when every mount chain includes `#[cfg(test)]`.
#[derive(Clone, Copy)]
enum DeclaredBuilds {
    AllBuilds,
    TestOnly,
}

impl DeclaredBuilds {
    const fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::TestOnly, Self::TestOnly) => Self::TestOnly,
            (Self::AllBuilds, Self::AllBuilds | Self::TestOnly)
            | (Self::TestOnly, Self::AllBuilds) => Self::AllBuilds,
        }
    }
}

struct DeclaredFile {
    paths:  BTreeSet<PathBuf>,
    mounts: DeclaredMounts,
    builds: DeclaredBuilds,
}

impl DeclaredFile {
    fn merge(&mut self, other: Self) {
        self.paths.extend(other.paths);
        self.builds = self.builds.merge(other.builds);
        self.mounts.insert(other.mounts.first);
        for mount in other.mounts.additional {
            self.mounts.insert(mount);
        }
    }
}

/// The result of every module declaration that names one file.
enum FileDeclaration {
    /// At least one declaration builds the file.
    Built(DeclaredFile),
    /// A constant false `cfg` stops every declaration, so no build compiles the file.
    SwitchedOff,
}

impl FileDeclaration {
    const fn built(&self) -> Option<&DeclaredFile> {
        match self {
            Self::Built(declared) => Some(declared),
            Self::SwitchedOff => None,
        }
    }

    /// `FileDeclaration::Built` takes priority, because another declaration can still build
    /// a file that a false `cfg` switches off.
    fn merge(&mut self, other: Self) {
        if let Self::Built(other_file) = other {
            match self {
                Self::Built(declared) => declared.merge(other_file),
                Self::SwitchedOff => *self = Self::Built(other_file),
            }
        }
    }
}

/// The builds that compile a module the walk reached.
/// An attribute on an ancestor's declaration limits its child modules too.
#[derive(Clone, Copy)]
enum ModuleReach {
    Built(DeclaredBuilds),
    SwitchedOff,
}

impl ModuleReach {
    fn child(self, declaration: &ItemMod) -> Self {
        match (self, attribute_build_gate(&declaration.attrs)) {
            (Self::SwitchedOff, _) | (_, AttributeBuildGate::NeverBuilt) => Self::SwitchedOff,
            (Self::Built(DeclaredBuilds::TestOnly), AttributeBuildGate::MayBuild) => {
                Self::Built(DeclaredBuilds::TestOnly)
            },
            (Self::Built(DeclaredBuilds::AllBuilds), AttributeBuildGate::MayBuild) => {
                Self::Built(match attribute_test_gate(&declaration.attrs) {
                    AttributeTestGate::DirectCfgTest => DeclaredBuilds::TestOnly,
                    AttributeTestGate::NotDirectCfgTest => DeclaredBuilds::AllBuilds,
                })
            },
        }
    }
}

/// A module the walk reached: its path, and the builds that compile it.
struct Declared {
    module_path:  Vec<String>,
    module_reach: ModuleReach,
}

struct ModuleWalk<'a> {
    sources:       &'a ParsedSources,
    crate_root_id: usize,
    declarations:  FxHashMap<SourcePathKey, FileDeclaration>,
    /// The `(file, module path)` pairs already being walked, so a `#[path]`
    /// cycle terminates while a file declared at two paths still records both.
    visiting:      FxHashSet<(SourcePathKey, Vec<String>)>,
}

impl ModuleWalk<'_> {
    fn declare(&mut self, file: &Path, module: &Declared) {
        let file_declaration = match module.module_reach {
            ModuleReach::Built(builds) => FileDeclaration::Built(DeclaredFile {
                paths: BTreeSet::from([file.to_path_buf()]),
                mounts: DeclaredMounts {
                    first:      DeclaredMount::new(module.module_path.clone(), self.crate_root_id),
                    additional: Vec::new(),
                },
                builds,
            }),
            ModuleReach::SwitchedOff => FileDeclaration::SwitchedOff,
        };
        self.declarations
            .entry(self.sources.path_key(file))
            .or_insert(FileDeclaration::SwitchedOff)
            .merge(file_declaration);
    }

    fn walk_file(
        &mut self,
        file: &Path,
        module: &Declared,
        module_directories: &ModuleDirectories,
    ) {
        let visit = (self.sources.path_key(file), module.module_path.clone());
        if !self.visiting.insert(visit.clone()) {
            return;
        }
        if let Ok(parsed_source) = self.sources.source(file)
            && let Ok(syntax) = parsed_source.syntax()
        {
            self.record_includes(file);
            self.walk_items(&syntax.items, module_directories, module);
        }
        self.visiting.remove(&visit);
    }

    /// Record in `ParsedSources` each file that a literal `include!` in `file` names,
    /// and each file that such an included file names in turn.
    fn record_includes(&self, file: &Path) {
        let mut pending = vec![file.to_path_buf()];
        while let Some(including_file) = pending.pop() {
            let Ok(parsed_source) = self.sources.source(&including_file) else {
                continue;
            };
            // Most files have no include, so the text decides before a syntax visit.
            if !parsed_source.text().contains("include") {
                continue;
            }
            let (Ok(syntax), Some(directory)) = (parsed_source.syntax(), including_file.parent())
            else {
                continue;
            };
            let mut includes = SourceReachEdges::default();
            includes.visit_file(syntax);
            for include in includes.targets {
                let SourceReachEdge::LiteralInclude(literal) = include else {
                    continue;
                };
                let included_file = directory.join(literal);
                if !self.sources.is_included(&included_file) {
                    self.sources.record_included(&included_file);
                    pending.push(included_file);
                }
            }
        }
    }

    fn walk_items(
        &mut self,
        items: &[Item],
        module_directories: &ModuleDirectories,
        module: &Declared,
    ) {
        for item in items {
            let Item::Mod(declaration) = item else {
                continue;
            };
            let module_name = declaration.ident.unraw().to_string();
            let mut module_path = module.module_path.clone();
            module_path.push(module_name);
            let child = Declared {
                module_path,
                module_reach: module.module_reach.child(declaration),
            };

            if let Some((_, inline_items)) = &declaration.content {
                for directory in module_directories.inside_inline_module(declaration) {
                    self.walk_items(inline_items, &directory, &child);
                }
                continue;
            }

            for module_file in module_directories.declared_module_files(declaration) {
                if !module_file.is_file() {
                    continue;
                }
                self.declare(&module_file, &child);
                self.walk_file(
                    &module_file,
                    &child,
                    &ModuleDirectories::for_file(&module_file),
                );
            }
        }
    }
}

enum SourceReachEdge {
    LiteralInclude(String),
    Unresolved,
    UnplacedModule,
}

#[derive(Default)]
struct SourceReachEdges {
    targets: Vec<SourceReachEdge>,
}

impl<'ast> Visit<'ast> for SourceReachEdges {
    fn visit_block(&mut self, node: &'ast Block) {
        // Block-local modules have no crate module path this walk can place.
        // Retaining Unknown protects their files without inventing a mount.
        for statement in &node.stmts {
            if matches!(statement, syn::Stmt::Item(Item::Mod(_))) {
                self.targets.push(SourceReachEdge::UnplacedModule);
            }
        }
        visit::visit_block(self, node);
    }

    fn visit_macro(&mut self, node: &'ast Macro) {
        if node
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident.unraw() == "include")
        {
            self.targets.push(
                node.parse_body_with(|input: ParseStream<'_>| -> syn::Result<LitStr> {
                    let literal = input.parse()?;
                    input.parse::<Option<Token![,]>>()?;
                    Ok(literal)
                })
                .map_or(SourceReachEdge::Unresolved, |literal| {
                    SourceReachEdge::LiteralInclude(literal.value())
                }),
            );
        }
        visit::visit_macro(self, node);
    }
}

/// Every file cargo compiles as a crate root under `source_root`.
fn crate_root_files(source_root: &Path) -> Vec<PathBuf> {
    let named_roots = ["lib.rs", "main.rs"]
        .into_iter()
        .map(|name| source_root.join(name));
    let binary_roots = fs::read_dir(source_root.join("bin"))
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|dir_entry| {
            let path = dir_entry.path();
            [path.join("main.rs"), path]
        });
    named_roots
        .chain(binary_roots)
        .filter(|path| path.extension().and_then(OsStr::to_str) == Some("rs") && path.is_file())
        .collect()
}

/// `path` with `.` and `..` components resolved without touching the filesystem.
///
/// A `#[path]` reaching out of its directory produces
/// `src/platform/../screen/capture_stream.rs`, which names the same file as
/// `src/screen/capture_stream.rs` but does not compare equal to it.
/// `SourcePathKey` uses this spelling when the full path does not exist.
pub(super) fn lexically_normalized(path: &Path) -> PathBuf {
    path.components()
        .fold(PathBuf::new(), |mut normalized_path, component| {
            match component {
                Component::CurDir => {},
                Component::ParentDir => {
                    if !normalized_path.pop() {
                        normalized_path.push(component);
                    }
                },
                named => normalized_path.push(named),
            }
            normalized_path
        })
}

fn path_from_meta(meta: &Meta) -> Option<String> {
    let Meta::NameValue(meta_name_value) = meta else {
        return None;
    };
    let Expr::Lit(expr_lit) = &meta_name_value.value else {
        return None;
    };
    let Lit::Str(path) = &expr_lit.lit else {
        return None;
    };
    Some(path.value())
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::path::Path;

    use tempfile::TempDir;
    use tempfile::tempdir;

    use super::FileModulePath;
    use super::ModuleDirectories;
    use super::ModuleMap;
    use crate::rust_syntax::ParsedSources;

    #[test]
    fn nonliteral_raw_includes_leave_source_reach_unresolved() {
        for name in ["r#include", "std::r#include"] {
            let dir = tempdir().expect("create source reach fixture");
            let root = dir.path().join("lib.rs");
            fs::write(&root, format!("{name}!(concat!(\"shared\", \".rs\"));\n"))
                .expect("write nonliteral include");
            let sources = ParsedSources::default();
            let error = ModuleMap::reachable_sources([root], &sources)
                .expect_err("nonliteral raw include must not claim complete source reach");
            assert!(error.to_string().contains("not a literal path"), "{error}");
        }
    }

    #[test]
    fn declarations_keep_the_first_mount_including_the_empty_crate_root_path() {
        let sources = ParsedSources::default();
        let mut walk = super::ModuleWalk {
            sources:       &sources,
            crate_root_id: 0,
            declarations:  rustc_hash::FxHashMap::default(),
            visiting:      rustc_hash::FxHashSet::default(),
        };
        let file = Path::new("/repo/src/shared.rs");
        let root = super::Declared {
            module_path:  Vec::new(),
            module_reach: super::ModuleReach::Built(super::DeclaredBuilds::TestOnly),
        };
        walk.declare(file, &root);
        walk.declare(file, &root);
        let mut module_map = ModuleMap {
            path_keys:    std::rc::Rc::clone(&sources.path_keys),
            declarations: walk.declarations,
        };
        assert!(module_map.is_test_only(file));
        assert!(!module_map.is_test_only(Path::new("/repo/src/undeclared.rs")));
        assert_eq!(
            module_map.declared_files().collect::<Vec<_>>(),
            vec![(file, FileModulePath::Known(Vec::new()))],
        );
        assert_eq!(
            module_map.file_module_path(Path::new("/repo/src"), file),
            Some(FileModulePath::Known(Vec::new())),
        );
        let declared = module_map
            .declarations
            .get_mut(&sources.path_key(file))
            .and_then(|file_declaration| match file_declaration {
                super::FileDeclaration::Built(declared) => Some(declared),
                super::FileDeclaration::SwitchedOff => None,
            })
            .expect("declared root");
        declared
            .mounts
            .insert(super::DeclaredMount::new(vec!["second".to_string()], 0));
        declared
            .mounts
            .insert(super::DeclaredMount::new(vec!["second".to_string()], 0));
        assert_eq!(declared.mounts.additional.len(), 1);
        assert_eq!(
            module_map.declared_files().collect::<Vec<_>>(),
            vec![(file, FileModulePath::SeveralParents)],
        );
    }

    #[test]
    fn merging_mount_chains_keeps_all_builds_when_any_target_is_ungated() {
        let crate_dir = tempdir().expect("create merged mount crate");
        let source_root = crate_dir.path();
        let gated = source_root.join("gated.rs");
        let plain = source_root.join("plain.rs");
        let shared = source_root.join("shared.rs");
        fs::write(&gated, "#[cfg(test)] #[path = \"shared.rs\"] mod shared;")
            .expect("write gated root");
        fs::write(&plain, "#[path = \"shared.rs\"] mod shared;").expect("write plain root");
        fs::write(&shared, "").expect("write shared module");
        let sources = ParsedSources::default();
        let gated_module_map =
            ModuleMap::for_crate_roots(&[gated.clone(), gated.clone()], &sources);
        assert!(gated_module_map.is_test_only(&shared));
        for roots in [
            [gated.clone(), plain.clone()],
            [plain.clone(), gated],
            [plain.clone(), plain],
        ] {
            let module_map = ModuleMap::for_crate_roots(&roots, &sources);
            assert!(!module_map.is_test_only(&shared));
            assert_eq!(
                module_map.file_module_path(source_root, &shared),
                Some(FileModulePath::Known(vec!["shared".to_string()])),
            );
            assert_eq!(
                module_map
                    .built_file(&sources.path_key(&shared))
                    .map(|declared| declared.mounts.additional.len()),
                Some(0)
            );
        }
    }

    #[test]
    fn module_mounts_preserve_explicit_precedence_and_nested_conditional_order() {
        let declaration = syn::parse_str(concat!(
            "#[cfg_attr(unix, path = \"conditional.rs\", ",
            "cfg_attr(test, path = \"nested.rs\"))] ",
            "#[path = \"direct.rs\"] ",
            "#[cfg_attr(windows, path = \"direct.rs\", path = \"conditional.rs\")] ",
            "mod r#type;",
        ))
        .expect("parse mixed mounts");
        let directories = ModuleDirectories::for_file(Path::new("/repo/src/owner.rs"));
        let expected = ["direct.rs", "conditional.rs", "nested.rs"]
            .map(|name| Path::new("/repo/src").join(name));
        assert_eq!(directories.declared_module_files(&declaration), expected);
        let inline = directories.inside_inline_module(&declaration);
        assert_eq!(
            inline
                .iter()
                .map(|directory| &directory.file)
                .collect::<Vec<_>>(),
            expected.iter().collect::<Vec<_>>()
        );
        assert!(
            inline
                .iter()
                .all(|directory| directory.file == directory.module)
        );
    }

    #[test]
    fn constant_predicate_decides_whether_a_path_applies() {
        let directories = ModuleDirectories::for_file(Path::new("/repo/src/lib.rs"));
        let with_default = ["child.rs", "child/mod.rs", "x.rs"].as_slice();
        for (attribute, expected) in [
            ("#[cfg_attr(true, path = \"x.rs\")]", ["x.rs"].as_slice()),
            ("#[cfg_attr(not(false), path = \"x.rs\")]", &["x.rs"]),
            (
                "#[cfg_attr(true, cfg_attr(true, path = \"x.rs\"))]",
                &["x.rs"],
            ),
            (
                "#[cfg_attr(true, cfg_attr(unix, path = \"x.rs\"))]",
                with_default,
            ),
            ("#[cfg_attr(false, path = \"x.rs\")]", with_default),
            ("#[cfg_attr(any(), path = \"x.rs\")]", with_default),
        ] {
            let declaration = syn::parse_str(&format!("{attribute} mod child;"))
                .expect("parse constant path predicate");
            assert_eq!(
                directories.declared_module_files(&declaration),
                expected
                    .iter()
                    .map(|name| Path::new("/repo/src").join(name))
                    .collect::<Vec<_>>(),
                "{attribute}"
            );
        }
    }

    #[test]
    fn a_path_behind_a_true_predicate_places_the_file_at_its_module() {
        let crate_dir = tempdir().expect("create constant path crate");
        let source_root = crate_dir.path();
        let file = source_root.join("x.rs");
        fs::write(
            source_root.join("lib.rs"),
            "#[cfg_attr(true, path = \"x.rs\")] mod child;",
        )
        .expect("write crate root");
        fs::write(&file, "").expect("write child module");
        let module_map = ModuleMap::resolve(source_root, &ParsedSources::default());
        assert_eq!(
            module_map.file_module_path(source_root, &file),
            Some(FileModulePath::Known(vec!["child".to_string()])),
        );
    }

    #[test]
    fn malformed_mounts_keep_defaults_and_valid_conditional_paths() {
        let declaration = syn::parse_str(concat!(
            "#[path] #[cfg_attr] ",
            "#[path = 7] #[cfg_attr(unix, path = 8, cfg_attr(test, path = \"test.rs\"))] ",
            "#[cfg_attr(unix, path =)] #[other(path = \"ignored.rs\")] mod r#type;",
        ))
        .expect("parse malformed mount payloads");
        let directories = ModuleDirectories::for_file(Path::new("/repo/src/owner.rs"));
        assert_eq!(
            directories.declared_module_files(&declaration),
            vec![
                Path::new("/repo/src/owner/type.rs").to_path_buf(),
                Path::new("/repo/src/owner/type/mod.rs").to_path_buf(),
                Path::new("/repo/src/test.rs").to_path_buf(),
            ]
        );
        let inline = directories.inside_inline_module(&declaration);
        assert_eq!(
            inline
                .iter()
                .map(|directory| directory.file.as_path())
                .collect::<Vec<_>>(),
            vec![
                Path::new("/repo/src/owner/type"),
                Path::new("/repo/src/test.rs")
            ]
        );
    }

    /// A `#[path]` written at the top level of a non-`mod.rs` file resolves
    /// against that file's directory, while a plain `mod name;` in the same file
    /// resolves against the module's own directory.
    #[test]
    fn top_level_path_attribute_resolves_against_the_file_directory() {
        let module_directories = ModuleDirectories::for_file(Path::new("/repo/src/a/b.rs"));
        assert_eq!(module_directories.file, Path::new("/repo/src/a"));
        assert_eq!(module_directories.module, Path::new("/repo/src/a/b"));
    }

    #[test]
    fn a_mod_rs_file_resolves_both_bases_against_its_own_directory() {
        let module_directories = ModuleDirectories::for_file(Path::new("/repo/src/a/mod.rs"));
        assert_eq!(module_directories.file, Path::new("/repo/src/a"));
        assert_eq!(module_directories.module, Path::new("/repo/src/a"));
    }

    #[test]
    fn an_inline_module_moves_both_bases_into_its_directory() {
        let declaration = syn::parse_str("mod inner {}").expect("parse inline module");
        let module_directories = ModuleDirectories::for_file(Path::new("/repo/src/a/b.rs"))
            .inside_inline_module(&declaration)
            .remove(0);
        assert_eq!(module_directories.file, Path::new("/repo/src/a/b/inner"));
        assert_eq!(module_directories.module, Path::new("/repo/src/a/b/inner"));
    }

    #[test]
    fn an_inline_path_attribute_resolves_child_files_at_its_declared_directory() {
        let crate_temp_dir = tempdir().expect("create inline mount crate");
        let source_root = crate_temp_dir.path().join("src");
        fs::create_dir_all(source_root.join("parent")).expect("create parent directory");
        fs::write(source_root.join("lib.rs"), "mod parent;\n").expect("write crate root");
        fs::write(source_root.join("parent/mod.rs"), "mod scan;\n").expect("write parent");
        fs::write(
            source_root.join("parent/scan.rs"),
            "#[cfg(test)]\n#[path = \".\"]\nmod tests { #[path = \"x.rs\"] mod x; }\n",
        )
        .expect("write inline test mount");
        fs::write(source_root.join("parent/x.rs"), "").expect("write test child");
        let module_map = ModuleMap::resolve(&source_root, &ParsedSources::default());
        assert_eq!(
            module_map.file_module_path(&source_root, &source_root.join("parent/x.rs")),
            Some(FileModulePath::Known(vec![
                "parent".to_string(),
                "scan".to_string(),
                "tests".to_string(),
                "x".to_string(),
            ]))
        );
        assert!(module_map.is_test_only(&source_root.join("parent/x.rs")));
    }

    #[test]
    fn a_crate_root_resolves_both_bases_against_its_own_directory() {
        let module_directories =
            ModuleDirectories::for_crate_root(Path::new("/repo/src/bin/tool.rs"));
        assert_eq!(module_directories.file, Path::new("/repo/src/bin"));
        assert_eq!(module_directories.module, Path::new("/repo/src/bin"));
    }

    /// rustc resolves `mod helper;` in the binary root `src/bin/tool.rs`
    /// against `src/bin`, not against `src/bin/tool` as it would for a
    /// non-root file named `tool.rs`.
    #[test]
    fn a_binary_root_declares_modules_beside_it() {
        let crate_temp_dir = tempdir().expect("create temp crate");
        let source_root = crate_temp_dir.path().join("src");
        let binary_dir = source_root.join("bin");
        fs::create_dir_all(binary_dir.join("tool")).expect("create bin dirs");
        fs::write(
            binary_dir.join("tool.rs"),
            "mod helper;
fn main() {}
",
        )
        .expect("write binary root");
        fs::write(binary_dir.join("helper.rs"), "").expect("write sibling helper");
        fs::write(binary_dir.join("tool/helper.rs"), "").expect("write nested helper");
        let module_map =
            ModuleMap::for_crate_root(&binary_dir.join("tool.rs"), &ParsedSources::default());

        assert_eq!(
            module_map.file_module_path(&source_root, &binary_dir.join("helper.rs")),
            Some(FileModulePath::Known(vec!["helper".to_string()]))
        );
        assert_eq!(
            module_map.file_module_path(&source_root, &binary_dir.join("tool/helper.rs")),
            Some(FileModulePath::Known(vec![
                "bin".to_string(),
                "tool".to_string(),
                "helper".to_string()
            ]))
        );
    }

    /// A root outside `src`, such as an integration test, walks the same way.
    #[test]
    fn one_crate_root_resolves_only_its_own_modules() {
        let crate_temp_dir = crate_with_detached_module();
        let tests_dir = crate_temp_dir.path().join("tests");
        fs::create_dir_all(tests_dir.join("common")).expect("create tests dirs");
        fs::write(
            tests_dir.join("it.rs"),
            "mod common;
",
        )
        .expect("write test root");
        fs::write(
            tests_dir.join("common/mod.rs"),
            "mod fixtures;
",
        )
        .expect("write common");
        fs::write(tests_dir.join("common/fixtures.rs"), "").expect("write fixtures");
        let module_map =
            ModuleMap::for_crate_root(&tests_dir.join("it.rs"), &ParsedSources::default());

        assert_eq!(
            module_map.file_module_path(&tests_dir, &tests_dir.join("common/fixtures.rs")),
            Some(FileModulePath::Known(vec![
                "common".to_string(),
                "fixtures".to_string()
            ]))
        );
        let source_root = crate_temp_dir.path().join("src");
        assert_eq!(
            module_map.file_module_path(&source_root, &source_root.join("stream/macos.rs")),
            Some(FileModulePath::Known(vec![
                "stream".to_string(),
                "macos".to_string()
            ]))
        );
    }

    /// The layout says `crate::stream::macos`; the `mod` declarations say
    /// `crate::platform::camera_stream`, and only the declarations decide what
    /// `super` names.
    #[test]
    fn a_path_attribute_moves_a_file_off_its_directory_module_path() {
        let crate_temp_dir = crate_with_detached_module();
        let source_root = crate_temp_dir.path().join("src");
        let module_map = ModuleMap::resolve(&source_root, &ParsedSources::default());

        assert_eq!(
            module_map.file_module_path(&source_root, &source_root.join("stream/macos.rs")),
            Some(FileModulePath::Known(vec![
                "platform".to_string(),
                "camera_stream".to_string()
            ]))
        );
        assert_eq!(
            module_map.file_module_path(&source_root, &source_root.join("stream/mod.rs")),
            Some(FileModulePath::Known(vec!["stream".to_string()]))
        );
    }

    #[test]
    fn a_file_no_mod_declaration_reaches_falls_back_to_its_directory() {
        let crate_temp_dir = crate_with_detached_module();
        let source_root = crate_temp_dir.path().join("src");
        fs::write(source_root.join("stream/orphan.rs"), "").expect("write orphan");
        let module_map = ModuleMap::resolve(&source_root, &ParsedSources::default());

        assert_eq!(
            module_map.file_module_path(&source_root, &source_root.join("stream/orphan.rs")),
            Some(FileModulePath::Known(vec![
                "stream".to_string(),
                "orphan".to_string()
            ]))
        );
    }

    #[test]
    fn a_file_two_parents_declare_has_no_single_module_path() {
        let crate_temp_dir = crate_with_detached_module();
        let source_root = crate_temp_dir.path().join("src");
        fs::write(
            source_root.join("platform/mod.rs"),
            "#[path = \"../stream/macos.rs\"]\nmod camera_stream;\n\
             #[path = \"../stream/macos.rs\"]\nmod camera_stream_again;\n",
        )
        .expect("write platform module");
        let module_map = ModuleMap::resolve(&source_root, &ParsedSources::default());

        assert_eq!(
            module_map.file_module_path(&source_root, &source_root.join("stream/macos.rs")),
            Some(FileModulePath::SeveralParents)
        );
    }

    /// A file compiles only under test when its own declaration or an
    /// ancestor's, file or inline, carries `#[cfg(test)]`.
    #[test]
    fn a_cfg_test_declaration_marks_its_file_and_the_files_below_it_test_only() {
        let crate_temp_dir = tempdir().expect("create temp crate");
        let source_root = crate_temp_dir.path().join("src");
        fs::create_dir_all(source_root.join("tests")).expect("create tests dir");
        fs::create_dir_all(source_root.join("gated/inner")).expect("create gated dir");
        fs::write(
            source_root.join("lib.rs"),
            "mod plain;\n#[cfg(test)]\nmod tests;\n\
             #[cfg(test)]\nmod gated {\n    mod inner;\n}\n",
        )
        .expect("write lib root");
        fs::write(source_root.join("plain.rs"), "").expect("write plain");
        fs::write(source_root.join("tests/mod.rs"), "mod helper;\n").expect("write tests");
        fs::write(source_root.join("tests/helper.rs"), "").expect("write helper");
        fs::write(source_root.join("gated/inner.rs"), "").expect("write inner");
        let module_map = ModuleMap::resolve(&source_root, &ParsedSources::default());

        assert!(!module_map.is_test_only(&source_root.join("lib.rs")));
        assert!(!module_map.is_test_only(&source_root.join("plain.rs")));
        assert!(module_map.is_test_only(&source_root.join("tests/mod.rs")));
        assert!(module_map.is_test_only(&source_root.join("tests/helper.rs")));
        assert!(module_map.is_test_only(&source_root.join("gated/inner.rs")));
    }

    /// A constant false `cfg` declares nothing. A second, switched-off mount must not take
    /// the single module path from a file that another declaration builds.
    #[test]
    fn a_switched_off_declaration_adds_no_mount_and_marks_its_files() {
        let crate_temp_dir = crate_with_detached_module();
        let source_root = crate_temp_dir.path().join("src");
        fs::create_dir_all(source_root.join("off/inner")).expect("create switched-off dir");
        fs::write(
            source_root.join("lib.rs"),
            "mod platform;\nmod stream;\n\
             #[cfg(false)]\n#[path = \"stream/macos.rs\"]\nmod again;\n\
             #[cfg(false)]\nmod off;\n",
        )
        .expect("write lib root");
        fs::write(source_root.join("off/mod.rs"), "mod inner { mod leaf; }\n")
            .expect("write switched-off module");
        fs::write(source_root.join("off/inner/leaf.rs"), "").expect("write switched-off child");
        let module_map = ModuleMap::resolve(&source_root, &ParsedSources::default());

        let built = source_root.join("stream/macos.rs");
        assert_eq!(
            module_map.file_module_path(&source_root, &built),
            Some(FileModulePath::Known(vec![
                "platform".to_string(),
                "camera_stream".to_string()
            ]))
        );
        assert!(!module_map.is_switched_off(&built));
        for file in ["off/mod.rs", "off/inner/leaf.rs"] {
            let file = source_root.join(file);
            assert!(module_map.is_switched_off(&file), "{}", file.display());
            assert!(
                module_map
                    .declared_files()
                    .all(|(declared, _)| declared != file)
            );
            assert_eq!(
                module_map
                    .scannable_module_path(&source_root, &file)
                    .expect("resolve switched-off file"),
                None
            );
        }
    }

    /// The order of the crate roots must not decide whether a built file stays built.
    #[test]
    fn a_built_declaration_takes_priority_over_a_switched_off_one_in_each_merge_order() {
        let crate_dir = tempdir().expect("create merged switched-off crate");
        let source_root = crate_dir.path();
        let built = source_root.join("built.rs");
        let switched_off = source_root.join("switched_off.rs");
        let shared = source_root.join("shared.rs");
        fs::write(&built, "mod shared;").expect("write building root");
        fs::write(&switched_off, "#[cfg(false)] mod shared;").expect("write switched-off root");
        fs::write(&shared, "").expect("write shared module");
        let sources = ParsedSources::default();
        for (crate_roots, is_switched_off) in [
            (vec![built.clone(), switched_off.clone()], false),
            (vec![switched_off.clone(), built], false),
            (vec![switched_off], true),
        ] {
            let module_map = ModuleMap::for_crate_roots(&crate_roots, &sources);
            assert_eq!(module_map.is_switched_off(&shared), is_switched_off);
            assert_eq!(
                module_map
                    .declared_files()
                    .any(|(declared, _)| declared == shared),
                !is_switched_off
            );
        }
    }

    /// `src/stream/macos.rs` sits under `stream` but is declared by `platform`,
    /// the layout cargo-mend used to read as `crate::stream::macos`.
    fn crate_with_detached_module() -> TempDir {
        let crate_temp_dir = tempdir().expect("create temp crate");
        let source_root = crate_temp_dir.path().join("src");
        fs::create_dir_all(source_root.join("platform")).expect("create platform dir");
        fs::create_dir_all(source_root.join("stream")).expect("create stream dir");
        fs::write(source_root.join("lib.rs"), "mod platform;\nmod stream;\n")
            .expect("write lib root");
        fs::write(
            source_root.join("platform/mod.rs"),
            "#[path = \"../stream/macos.rs\"]\nmod camera_stream;\n",
        )
        .expect("write platform module");
        fs::write(
            source_root.join("stream/mod.rs"),
            "pub(crate) struct CameraFrame;\n",
        )
        .expect("write stream module");
        fs::write(
            source_root.join("stream/macos.rs"),
            "use crate::stream::CameraFrame;\n",
        )
        .expect("write detached module");
        crate_temp_dir
    }
}
