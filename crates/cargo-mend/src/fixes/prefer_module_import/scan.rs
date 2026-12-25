use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::ops::Range;
use std::path::Path;

use anyhow::Context;
use anyhow::Result;
use proc_macro2::LineColumn;
use syn::File;
use syn::Item;
use syn::spanned::Spanned;
use syn::visit::Visit;

use super::bare_reference::BareReference;
use super::descendant_imports;
use super::function_imports::ImportDetector;
use super::function_imports::ImportTarget;
use super::function_imports::RawCandidate;
use super::inline_calls;
use super::inline_calls::InlineCallCandidate;
use super::inline_calls::InlineCallDetector;
use super::references::ImportReference;
use super::references::ImportedNames;
use super::references::ReferenceCollector;
use super::support;
use super::support::CrateSources;
use super::support::SourceSpan;
use crate::compiler::SOURCE_DIR_SRC;
use crate::config::DiagnosticCode;
use crate::fixes::facade_redirect::NamingTokens;
use crate::fixes::imports::ConditionalAttributes;
use crate::fixes::imports::ImportGroup;
use crate::fixes::imports::ImportProposal;
use crate::fixes::imports::ImportReservation;
use crate::fixes::imports::ImportSource;
use crate::fixes::imports::ModuleImports;
use crate::fixes::imports::RewrittenPaths;
use crate::fixes::imports::UseFix;
use crate::fixes::imports::ValidatedFixSet;
use crate::reporting::Finding;
use crate::reporting::FixSupport;
use crate::reporting::ItemVisibility;
use crate::reporting::Severity;
use crate::rust_syntax::ModuleMap;
use crate::rust_syntax::ParsedSources;
use crate::selection::Selection;

pub(crate) struct PreferModuleImportScan {
    pub findings: Vec<Finding>,
    pub fixes:    ValidatedFixSet,
}

/// File text and its checked index are constructed together and shared by every scan pass.
pub(super) struct ScanFileContext<'a> {
    analysis_root:   &'a Path,
    pub(super) path: &'a Path,
    text:            &'a str,
    source:          ImportSource<'a>,
}

impl<'a> ScanFileContext<'a> {
    pub(super) fn new(analysis_root: &'a Path, path: &'a Path, text: &'a str) -> Self {
        Self {
            analysis_root,
            path,
            text,
            source: ImportSource::new(text),
        }
    }

    pub(super) const fn source(&self) -> &ImportSource<'a> { &self.source }

    pub(super) const fn text(&self) -> &'a str { self.text }

    pub(super) fn display_path(&self) -> String {
        self.path
            .strip_prefix(self.analysis_root)
            .unwrap_or(self.path)
            .to_string_lossy()
            .replace('\\', "/")
    }
}

#[derive(Clone, Copy)]
enum FunctionImportPolicy<'a> {
    Parent,
    Module { name: &'a str },
}

impl<'a> From<(&'a str, ImportTarget)> for FunctionImportPolicy<'a> {
    fn from((name, target): (&'a str, ImportTarget)) -> Self {
        match target {
            ImportTarget::ParentModule => Self::Parent,
            ImportTarget::OtherModule => Self::Module { name },
        }
    }
}

impl FunctionImportPolicy<'_> {
    fn finding_text(self, function: &RawCandidate) -> (String, String) {
        match self {
            Self::Parent => (
                format!(
                    "drop the import and call `super::{}` directly",
                    function.function_name
                ),
                format!(
                    "remove this `use` and call `super::{}` at the use sites",
                    function.function_name
                ),
            ),
            Self::Module { name } => (
                format!(
                    "import the module `{name}` instead of the function `{}`",
                    function.function_name
                ),
                format!("consider using: `{}`", function.replacement_use),
            ),
        }
    }

    /// `depth_below_import` counts the inline `mod` levels from the scope of the import to the
    /// reference.
    fn reference(self, name: &str, depth_below_import: usize) -> String {
        match self {
            Self::Parent => format!("{}{name}", "super::".repeat(depth_below_import + 1)),
            Self::Module { name: module } => format!("{module}::{name}"),
        }
    }

    fn import_plan(
        self,
        owner: &mut ModuleImports,
        offset: usize,
        path: &str,
        gates: &ConditionalAttributes,
    ) -> ImportRewritePlan {
        match self {
            Self::Parent => ImportRewritePlan::DeleteRedundant,
            Self::Module { .. } => match owner.reserve_module(offset, path, gates) {
                ImportReservation::Existing => ImportRewritePlan::DeleteRedundant,
                ImportReservation::Planned => ImportRewritePlan::DeleteDuplicate,
                ImportReservation::Added => ImportRewritePlan::ReplaceWithModule,
            },
        }
    }
}

enum ImportRewritePlan {
    DeleteRedundant,
    ReplaceWithModule,
    DeleteDuplicate,
}

/// A function import whose coordinates and diagnostic line belong to the scanned source.
/// Missing lines cannot become empty diagnostic text.
struct FunctionSourceLocation<'a> {
    span: SourceSpan<'a>,
}

/// References stay attached to the candidate and import group that justify their edits.
/// Edit construction cannot silently omit a reference or lose its group in a second lookup.
struct RewriteBinding<'a> {
    function:   &'a RawCandidate,
    location:   FunctionSourceLocation<'a>,
    group:      ImportGroup,
    references: Vec<&'a BareReference>,
}

impl<'a> RewriteBinding<'a> {
    fn collect(
        source: &ImportSource<'a>,
        candidates: &'a BTreeMap<String, Vec<RawCandidate>>,
        references: &'a [ImportReference],
    ) -> Result<Vec<Self>> {
        let mut bindings: Vec<Self> = Vec::new();
        let mut indexes_by_import_start = BTreeMap::new();
        for function in candidates.values().flatten() {
            indexes_by_import_start.insert(function.span_start, bindings.len());
            bindings.push(Self {
                function,
                location: FunctionSourceLocation {
                    span: support::SourceSpan::new(source, function.span_start, function.span_end)?,
                },
                group: ImportGroup {
                    bare_name: function.module_name.clone(),
                    full_path: function.absolute_module.join("::"),
                },
                references: Vec::new(),
            });
        }
        for reference in references {
            // An import that is not a candidate stays, so its references stay too.
            if let Some(index) = indexes_by_import_start.get(&reference.import_start) {
                bindings[*index].references.push(&reference.bare_reference);
            }
        }
        Ok(bindings)
    }

    fn policy(&self) -> FunctionImportPolicy<'_> {
        FunctionImportPolicy::from((
            self.function.module_name.as_str(),
            self.function.import_target,
        ))
    }
}

pub(super) struct InlineCallFindingInputs<'a> {
    pub(super) candidates:     &'a [InlineCallCandidate],
    pub(super) imports:        &'a mut ModuleImports,
    pub(super) file_insertion: FileInsertionSite,
}

/// Where a file-level `use` goes: after the last top-level `use`, before the first item,
/// or at the start of an empty file. `BeforeFirstItem` and `EmptyFile` have no existing
/// top-level `use`, so inserted imports need a blank line separating them from any following item.
#[derive(Clone, Copy)]
pub(super) enum FileInsertionSite {
    AfterImport { offset: usize },
    BeforeFirstItem { offset: usize },
    EmptyFile,
}

impl FileInsertionSite {
    pub(super) const fn offset(self) -> usize {
        match self {
            Self::AfterImport { offset } | Self::BeforeFirstItem { offset } => offset,
            Self::EmptyFile => 0,
        }
    }
}

pub(crate) fn scan_selection(
    selection: &Selection,
    sources: &ParsedSources,
) -> Result<PreferModuleImportScan> {
    let mut all_findings = Vec::new();
    let mut all_fixes = Vec::new();
    for package_root in &selection.package_roots {
        let source_root = package_root.join(SOURCE_DIR_SRC);
        let module_map = sources.module_map(&source_root);
        // The library of the package is an external crate for its other targets. A file can belong
        // to more than one target, so the name counts in each file.
        let external_crates = selection
            .package_at(package_root)
            .map_or_default(|package| {
                package
                    .dependency_names
                    .iter()
                    .cloned()
                    .chain(package.library_name())
                    .collect::<BTreeSet<_>>()
            });
        for path in ModuleImports::source_files(sources, package_root) {
            let (findings, fixes) = scan_file(
                selection.analysis_root.as_path(),
                CrateSources {
                    source_root: &source_root,
                    sources,
                },
                &path,
                &module_map,
                &external_crates,
            )?;
            all_findings.extend(findings);
            all_fixes.extend(fixes);
        }
    }
    all_findings.sort_by(|left, right| {
        (&left.path, left.line, left.column).cmp(&(&right.path, right.line, right.column))
    });
    all_findings.dedup_by(|left, right| {
        left.path == right.path && left.line == right.line && left.column == right.column
    });
    Ok(PreferModuleImportScan {
        findings: all_findings,
        fixes:    ValidatedFixSet::try_from((all_fixes, sources))?,
    })
}

fn scan_file(
    analysis_root: &Path,
    crate_sources: CrateSources<'_>,
    path: &Path,
    module_map: &ModuleMap,
    external_crates: &BTreeSet<String>,
) -> Result<(Vec<Finding>, Vec<UseFix>)> {
    if crate_sources.sources.is_included(path) {
        return Ok((Vec::new(), Vec::new()));
    }
    let Some(current_module_path) =
        module_map.scannable_module_path(crate_sources.source_root, path)?
    else {
        return Ok((Vec::new(), Vec::new()));
    };
    let source = crate_sources
        .sources
        .source(path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let syntax = source
        .syntax()
        .with_context(|| format!("failed to parse {}", path.display()))?;
    let text = source.text();
    let analysis_root = crate_sources.sources.path_key(analysis_root);
    let file_key = crate_sources.sources.path_key(path);
    let file_context = ScanFileContext::new(analysis_root.as_path(), file_key.as_path(), text);
    let indexed = file_context.source();

    let (raw_candidates, mut inline_candidates) =
        detect_candidates(crate_sources, indexed, &current_module_path, syntax);
    if raw_candidates.is_empty() && inline_candidates.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }

    let mut imports = ModuleImports::from_syntax(syntax, indexed, &current_module_path)?
        .with_included_text(crate_sources.sources.included_text(path))
        .with_external_crates(external_crates.clone());

    let mut module_to_functions = fixable_function_candidates(
        &FileScope {
            file_context: &file_context,
            syntax,
            module_map,
            crate_sources,
            current_module_path: &current_module_path,
            imports: &imports,
        },
        raw_candidates,
        &mut inline_candidates,
    )?;

    if module_to_functions.is_empty() && inline_candidates.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }

    let imported_names = collect_imported_names(&module_to_functions, &inline_candidates);
    let mut collector = ReferenceCollector::new(
        indexed,
        crate_sources,
        &current_module_path,
        &imported_names,
    );
    Visit::visit_file(&mut collector, syntax);

    drop_preserved_import_candidates(
        &collector.preserved_imports,
        &collector.kept_imports,
        &mut module_to_functions,
    );
    inline_candidates.retain(|candidate| match candidate.import_target {
        ImportTarget::ParentModule => true,
        ImportTarget::OtherModule => collector.short_calls.contains(&candidate.prefix_start),
    });
    let references = collector.references?;
    let bindings = RewriteBinding::collect(indexed, &module_to_functions, &references)?;

    let (mut findings, mut fixes) =
        build_findings_and_fixes(&file_context, &bindings, &mut imports);

    if !inline_candidates.is_empty() {
        let file_insertion = file_level_insertion(syntax, text, indexed)?;
        let (inline_findings, inline_use_fixes) =
            inline_calls::build_inline_call_findings_and_fixes(
                &file_context,
                &mut InlineCallFindingInputs {
                    candidates: &inline_candidates,
                    imports: &mut imports,
                    file_insertion,
                },
            )?;
        findings.extend(inline_findings);
        fixes.extend(inline_use_fixes);
    }

    Ok((findings, fixes))
}

/// The function import and inline call candidates the two detectors find in
/// `syntax`.
fn detect_candidates<'a>(
    crate_sources: CrateSources<'a>,
    source: &ImportSource<'a>,
    current_module_path: &'a [String],
    syntax: &File,
) -> (Vec<RawCandidate>, Vec<InlineCallCandidate>) {
    let declared_modules = collect_declared_modules(syntax);
    let mut import_detector = ImportDetector {
        crate_sources,
        current_module_path: current_module_path.to_vec(),
        inline_scope: Vec::new(),
        declared_modules: &declared_modules,
        candidates: Vec::new(),
    };
    import_detector.visit_file(syntax, source);
    let mut inline_call_detector = InlineCallDetector {
        crate_sources,
        current_module_path,
        declared_modules: &declared_modules,
        candidates: Vec::new(),
        inline_mod_depth: 0,
        conditional_attributes: ConditionalAttributes::default(),
    };
    inline_call_detector.visit_file(syntax, source);
    (import_detector.candidates, inline_call_detector.candidates)
}

fn collect_imported_names(
    module_to_functions: &BTreeMap<String, Vec<RawCandidate>>,
    inline_candidates: &[InlineCallCandidate],
) -> ImportedNames {
    let functions = || module_to_functions.values().flatten();
    ImportedNames {
        functions:       functions()
            .map(|candidate| candidate.function_name.clone())
            .collect(),
        written_modules: functions()
            .filter(|candidate| candidate.import_target == ImportTarget::OtherModule)
            .map(|candidate| (candidate.span_start, candidate.absolute_module.clone()))
            .collect(),
        inline_calls:    inline_candidates
            .iter()
            .filter(|candidate| candidate.import_target == ImportTarget::OtherModule)
            .map(|candidate| (candidate.prefix_start, candidate.absolute_module.clone()))
            .collect(),
    }
}

/// What the candidate drops read about the scanned file.
pub(super) struct FileScope<'a> {
    file_context:                   &'a ScanFileContext<'a>,
    pub(super) syntax:              &'a File,
    pub(super) module_map:          &'a ModuleMap,
    pub(super) crate_sources:       CrateSources<'a>,
    pub(super) current_module_path: &'a [String],
    pub(super) imports:             &'a ModuleImports,
}

/// The function import candidates grouped by module, without those whose
/// rewrite would not compile; drops the colliding inline call candidates too.
fn fixable_function_candidates(
    scope: &FileScope<'_>,
    candidates: Vec<RawCandidate>,
    inline_candidates: &mut Vec<InlineCallCandidate>,
) -> Result<BTreeMap<String, Vec<RawCandidate>>> {
    let mut module_to_functions = group_candidates_by_module(candidates);

    drop_names_of_included_text(scope.imports, &mut module_to_functions);

    drop_colliding_candidates(
        scope.file_context,
        scope.imports,
        &mut module_to_functions,
        inline_candidates,
    )?;

    descendant_imports::drop_candidates_reached_by_descendants(
        scope,
        &mut module_to_functions,
        inline_candidates,
    );

    // `drop_candidates_colliding_with_each_other` runs after the other filters so they can remove
    // one side and eliminate a collision.
    drop_candidates_colliding_with_each_other(&mut module_to_functions, inline_candidates);

    Ok(module_to_functions)
}

fn group_candidates_by_module(
    candidates: Vec<RawCandidate>,
) -> BTreeMap<String, Vec<RawCandidate>> {
    let mut grouped: BTreeMap<String, Vec<RawCandidate>> = BTreeMap::new();
    for candidate in candidates {
        grouped
            .entry(candidate.module_path.clone())
            .or_default()
            .push(candidate);
    }
    grouped
}

fn collect_declared_modules(syntax: &File) -> BTreeSet<String> {
    syntax
        .items
        .iter()
        .filter_map(|item| {
            if let Item::Mod(item_mod) = item
                && item_mod.content.is_none()
            {
                Some(item_mod.ident.to_string())
            } else {
                None
            }
        })
        .collect()
}

/// Drop candidates that would bind one module name to two different modules in
/// the same scope. Two deep imports whose modules share a leaf name — say
/// `crate::orbit_cam::controller` alongside `crate::free_cam::controller` — each
/// want `use <leaf>;`, which collides (E0252) and leaves the call sites
/// resolving to whichever import won (E0425).
///
/// The combining layer drops these fixes before anything is written, so
/// reporting them advertised a fix that never arrived: every run named the same
/// two imports as fixable, wrote nothing, and named them again. Leave them
/// untouched, as [`drop_colliding_candidates`] does for the same collision
/// against an import the file already has.
fn drop_candidates_colliding_with_each_other(
    module_to_functions: &mut BTreeMap<String, Vec<RawCandidate>>,
    inline_candidates: &mut Vec<InlineCallCandidate>,
) {
    // `InlineCallDetector` detects `InlineCallCandidate` values only at file top level, so their
    // scope is always the empty chain — the same key the detector gives a
    // top-level `RawCandidate`.
    let mut name_to_modules: BTreeMap<(Vec<String>, String), BTreeSet<Vec<String>>> =
        BTreeMap::new();
    for candidate in module_to_functions.values().flatten() {
        name_to_modules
            .entry((
                candidate.inline_scope.clone(),
                candidate.module_name.clone(),
            ))
            .or_default()
            .insert(candidate.absolute_module.clone());
    }
    for candidate in inline_candidates.iter() {
        name_to_modules
            .entry((Vec::new(), candidate.module_name.clone()))
            .or_default()
            .insert(candidate.absolute_module.clone());
    }

    let colliding: BTreeSet<(Vec<String>, String)> = name_to_modules
        .into_iter()
        .filter(|(_, modules)| modules.len() > 1)
        .map(|(key, _)| key)
        .collect();

    if colliding.is_empty() {
        return;
    }

    module_to_functions.retain(|_, functions| {
        functions.retain(|candidate| {
            !colliding.contains(&(
                candidate.inline_scope.clone(),
                candidate.module_name.clone(),
            ))
        });
        !functions.is_empty()
    });
    inline_candidates
        .retain(|candidate| !colliding.contains(&(Vec::new(), candidate.module_name.clone())));
}

/// Drop candidates whose target module name is already bound in the same scope
/// to a *different* module. Introducing `use <module>;` would collide with that
/// existing import (E0252), and rewriting the call to `name::fn(...)` would
/// resolve to the wrong module (E0425). A glob import in that scope can also
/// bring in the name: when the file uses the name outside the paths that the
/// fix rewrites, `use <module>;` would hide the glob's binding there (E0425).
/// The same rule applies to an external crate with that name.
/// Leave such imports untouched rather than emit an unfixable finding.
///
/// A fix for one module rewrites every candidate path to that module, so each
/// `use` item of the module and the `crate::module::` prefix of each inline
/// call to it are excluded from the usage check. The fix does not rewrite the
/// leaf of an inline call or its generic arguments, so those stay in the check.
/// An `ImportTarget::ParentModule` candidate adds no `use` and rewrites to
/// `super::`, so it cannot collide and is kept.
fn drop_colliding_candidates(
    file_context: &ScanFileContext<'_>,
    imports: &ModuleImports,
    module_to_functions: &mut BTreeMap<String, Vec<RawCandidate>>,
    inline_candidates: &mut Vec<InlineCallCandidate>,
) -> Result<()> {
    let source = file_context.source();
    let mut rewritten_ranges: BTreeMap<Vec<String>, Vec<Range<usize>>> = BTreeMap::new();
    for candidate in module_to_functions.values().flatten() {
        let span = SourceSpan::new(source, candidate.span_start, candidate.span_end)?;
        rewritten_ranges
            .entry(candidate.absolute_module.clone())
            .or_default()
            .push(span.start().byte()..span.end());
    }
    for candidate in inline_candidates.iter() {
        let span = SourceSpan::new(source, candidate.prefix_start, candidate.leaf_start)?;
        rewritten_ranges
            .entry(candidate.absolute_module.clone())
            .or_default()
            .push(span.start().byte()..span.end());
    }
    let naming_tokens = NamingTokens::from(file_context.text());
    let rewritten_paths = |absolute_module: &[String]| {
        RewrittenPaths::new(
            &naming_tokens,
            rewritten_ranges
                .get(absolute_module)
                .map_or_default(Vec::as_slice),
        )
    };
    module_to_functions.retain(|_, functions| {
        functions.retain(|candidate| match candidate.import_target {
            ImportTarget::ParentModule => true,
            ImportTarget::OtherModule => !imports.collides(
                imports.offset_for_scope(&candidate.inline_scope),
                &candidate.module_name,
                &candidate.absolute_module,
                &ImportProposal::RewriteAt(candidate.span_start),
                &rewritten_paths(&candidate.absolute_module),
            ),
        });
        !functions.is_empty()
    });
    inline_candidates.retain(|candidate| match candidate.import_target {
        ImportTarget::ParentModule => true,
        ImportTarget::OtherModule => !imports.collides(
            0,
            &candidate.module_name,
            &candidate.absolute_module,
            &ImportProposal::Addition,
            &rewritten_paths(&candidate.absolute_module),
        ),
    });
    Ok(())
}

/// Drop candidates whose function the text that `include!` adds can call. The rewrite
/// cannot change those calls, so removing the import would leave them unresolved (E0425).
fn drop_names_of_included_text(
    imports: &ModuleImports,
    module_to_functions: &mut BTreeMap<String, Vec<RawCandidate>>,
) {
    module_to_functions.retain(|_, functions| {
        functions.retain(|candidate| {
            !imports.included_text_can_use(
                imports.offset_for_scope(&candidate.inline_scope),
                &candidate.function_name,
            )
        });
        !functions.is_empty()
    });
}

/// Drop candidates whose imports `preserved_imports` keeps, because an attribute
/// or a macro names them, or a struct field shorthand uses them. The rewrite
/// cannot change those uses into paths, so removing the import would leave them
/// unresolved (E0425). `preserved_imports` also has a name whose call can reach a
/// different binding in some build, because one path cannot name both targets.
///
/// `kept_imports` drops one candidate by its `span_start`. `RewriteBinding::collect` connects a
/// call to its import by the same start, so the calls of a dropped candidate get no edit.
fn drop_preserved_import_candidates(
    preserved_names: &BTreeSet<String>,
    kept_imports: &BTreeSet<LineColumn>,
    module_to_functions: &mut BTreeMap<String, Vec<RawCandidate>>,
) {
    module_to_functions.retain(|_, functions| {
        functions.retain(|candidate| {
            !preserved_names.contains(&candidate.function_name)
                && !kept_imports.contains(&candidate.span_start)
        });
        !functions.is_empty()
    });
}

fn file_level_insertion(
    syntax: &File,
    text: &str,
    source: &ImportSource<'_>,
) -> Result<FileInsertionSite> {
    let mut last_use_end: Option<usize> = None;
    let mut first_item_start: Option<usize> = None;
    for item in &syntax.items {
        let item_start = support::offset(source, item.span().start())?.byte();
        first_item_start.get_or_insert(item_start);
        if let Item::Use(item_use) = item {
            let end = support::offset(source, item_use.span().end())?.byte();
            let end = if text.as_bytes().get(end) == Some(&b'\n') {
                end + 1
            } else {
                end
            };
            last_use_end = Some(end);
        }
    }
    Ok(match (last_use_end, first_item_start) {
        (Some(offset), _) => FileInsertionSite::AfterImport { offset },
        (None, Some(offset)) => FileInsertionSite::BeforeFirstItem { offset },
        (None, None) => FileInsertionSite::EmptyFile,
    })
}

fn build_findings_and_fixes(
    file_context: &ScanFileContext<'_>,
    bindings: &[RewriteBinding<'_>],
    imports: &mut ModuleImports,
) -> (Vec<Finding>, Vec<UseFix>) {
    let display_path = file_context.display_path();
    let mut findings = Vec::new();
    let mut fixes = Vec::new();

    for binding in bindings {
        let policy = binding.policy();
        findings.push(build_function_finding(binding, &display_path, policy));
        fixes.push(build_function_use_fix(
            binding,
            file_context,
            imports,
            policy,
        ));
    }
    for binding in bindings {
        fixes.extend(build_reference_fixes(file_context, binding));
    }

    (findings, fixes)
}

fn build_function_finding(
    binding: &RewriteBinding<'_>,
    display_path: &str,
    policy: FunctionImportPolicy<'_>,
) -> Finding {
    let function = binding.function;
    let source_line = binding.location.span.start().source_line().to_string();

    let (message, suggestion) = policy.finding_text(function);

    Finding {
        disposition: Finding::disposition(
            DiagnosticCode::PreferModuleImport,
            Severity::Warning,
            FixSupport::PreferModuleImport,
        ),
        diagnostic_code: DiagnosticCode::PreferModuleImport,
        path: display_path.to_string(),
        line: function.span_start.line,
        column: function.span_start.column + 1,
        highlight_len: function.function_name.len().max(1),
        source_line,
        item: None,
        message,
        suggestion: Some(suggestion),
        related: None,
        item_visibility: ItemVisibility::default(),
    }
}

fn build_function_use_fix(
    binding: &RewriteBinding<'_>,
    file_context: &ScanFileContext<'_>,
    imports: &mut ModuleImports,
    policy: FunctionImportPolicy<'_>,
) -> UseFix {
    let function = binding.function;
    let byte_start = binding.location.span.start().byte();
    let byte_end = binding.location.span.end();
    let byte_end_with_newline = if file_context.text.as_bytes().get(byte_end) == Some(&b'\n') {
        byte_end + 1
    } else {
        byte_end
    };
    let group = Some(binding.group.clone());
    let fix = match policy.import_plan(
        imports,
        byte_start,
        &function.module_path,
        &function.conditional_attributes,
    ) {
        ImportRewritePlan::DeleteRedundant | ImportRewritePlan::DeleteDuplicate => UseFix {
            path:         file_context.path.to_path_buf(),
            start:        byte_start,
            end:          byte_end_with_newline,
            replacement:  String::new(),
            import_group: group,
            finding:      None,
        },
        ImportRewritePlan::ReplaceWithModule => UseFix {
            path:         file_context.path.to_path_buf(),
            start:        byte_start,
            end:          byte_end,
            replacement:  replacement_use_with_conditional_attributes(function),
            import_group: group,
            finding:      None,
        },
    };
    fix.with_finding(DiagnosticCode::PreferModuleImport, function.span_start.line)
}

fn replacement_use_with_conditional_attributes(function: &RawCandidate) -> String {
    if function.conditional_attributes.is_empty() {
        return function.replacement_use.clone();
    }

    let mut replacement = function.conditional_attributes.render("");
    replacement.push_str(&" ".repeat(function.span_start.column));
    replacement.push_str(&function.replacement_use);
    replacement
}

fn build_reference_fixes(
    file_context: &ScanFileContext<'_>,
    binding: &RewriteBinding<'_>,
) -> Vec<UseFix> {
    // A lookup in `LexicalScopes` finds an import only in a module that encloses the
    // reference, so `import_depth` is never more than `inline_mod_depth`.
    let import_depth = binding.function.inline_scope.len();
    binding
        .references
        .iter()
        .map(|reference| {
            UseFix {
                path:         file_context.path.to_path_buf(),
                start:        reference.byte_start,
                end:          reference.byte_end,
                replacement:  binding
                    .policy()
                    .reference(&reference.name, reference.inline_mod_depth - import_depth),
                import_group: Some(binding.group.clone()),
                finding:      None,
            }
            .with_finding(
                DiagnosticCode::PreferModuleImport,
                binding.function.span_start.line,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::cmp::Reverse;
    use std::collections::BTreeMap;
    use std::collections::BTreeSet;
    use std::path::Path;

    use anyhow::Context;
    use proc_macro2::LineColumn;
    use syn::Item;
    use syn::Stmt;

    use super::FunctionImportPolicy;
    use super::ImportRewritePlan;
    use crate::fixes::fixture_analysis;
    use crate::fixes::imports::ImportSource;
    use crate::fixes::imports::ModuleImports;
    use crate::rust_syntax::ParsedSources;
    use crate::selection::CARGO_TARGET_KIND_BIN;
    use crate::selection::Selection;

    /// `first` and `second` each have a module `tools`. `first` also has a function `tools`.
    const MODULES_WITH_A_FUNCTION: &str = "\
        mod first { pub mod tools { pub fn run() {} pub fn help() {} } pub fn tools() {} }\n\
        mod second { pub mod helpers { pub fn run() {} } pub mod tools { pub fn help() {} } }\n";
    /// The function `tools` of the file is in scope next to the import in the block.
    const BLOCK_IMPORT_NEAR_A_FUNCTION: &str = "\
        fn tools() {}\n\
        fn check() { use crate::first::tools::run; run(); tools(); }\n";
    const REWRITTEN_BLOCK_IMPORT_NEAR_A_FUNCTION: &str = "\
        fn tools() {}\n\
        fn check() { use crate::first::tools; tools::run(); tools(); }\n";
    /// An external crate with the module name, from a dependency or the library of the package.
    const EXTERNAL_CRATE: &str = "tools";
    const FIRST_FILE: (&str, &str) = (
        "src/first.rs",
        "pub mod tools { pub fn run() {} pub fn help() {} }\n",
    );
    const FIRST_FILE_WITH_A_FUNCTION: (&str, &str) = (
        "src/first.rs",
        "pub mod tools { pub fn run() {} pub fn help() {} }\npub fn tools() {}\n",
    );
    const SECOND_FILE: (&str, &str) = ("src/second.rs", "pub mod tools { pub fn help() {} }\n");
    const OWN_FILE: (&str, &str) = ("src/own.rs", "pub fn tools() {}\n");
    /// The file that holds the import in a fixture of `rewrite_user_file`.
    const USER_FILE: &str = "src/user.rs";
    const CHILD_FILE: &str = "src/user/child.rs";

    #[test]
    fn module_import_keeps_test_binding_reached_through_super() -> anyhow::Result<()> {
        assert_super_reference_preserved(
            "#[cfg(test)]",
            "#[cfg(test)] mod tests { #[test] fn check() { super::contrast_failures(); } }",
            &[],
        )
    }

    #[test]
    fn module_import_keeps_ungated_binding_reached_through_super() -> anyhow::Result<()> {
        assert_super_reference_preserved(
            "",
            "mod child { pub fn check() { super::contrast_failures(); } }",
            &[],
        )
    }

    #[test]
    fn module_import_keeps_binding_reached_through_nested_super() -> anyhow::Result<()> {
        assert_super_reference_preserved(
            "",
            "mod child { mod nested { pub fn check() { super::super::contrast_failures(); } } }",
            &[],
        )
    }

    #[test]
    fn module_import_keeps_binding_reached_through_file_child_super() -> anyhow::Result<()> {
        assert_super_reference_preserved(
            "#[cfg(test)]",
            "#[cfg(test)] mod tests;",
            &[(
                "tests.rs",
                "#[test] fn check() { super::contrast_failures(); }",
            )],
        )
    }

    #[test]
    fn module_import_keeps_binding_reached_through_macro_super() -> anyhow::Result<()> {
        assert_super_reference_preserved(
            "#[cfg(test)]",
            "#[cfg(test)] mod tests { #[test] fn check() { assert_eq!(super::contrast_failures(), ()); } }",
            &[],
        )
    }

    fn assert_super_reference_preserved(
        gate: &str,
        child: &str,
        child_sources: &[(&str, &str)],
    ) -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("lib.rs");
        let text = format!(
            "mod helpers {{ mod contrast {{ pub fn failures() {{}} }}\n\
             pub mod support {{ pub(crate) use super::contrast::failures as contrast_failures; }} }}\n\
             {gate}\nuse crate::helpers::support::contrast_failures;\n{child}\n"
        );
        std::fs::write(&path, &text)?;
        for (file, source) in child_sources {
            std::fs::write(dir.path().join(file), source)?;
        }
        for pass in 0..2 {
            let sources = ParsedSources::default();
            let module_map = sources.module_map(dir.path());
            let (findings, fixes) = super::scan_file(
                dir.path(),
                super::CrateSources {
                    source_root: dir.path(),
                    sources:     &sources,
                },
                &path,
                &module_map,
                &BTreeSet::new(),
            )?;
            if pass == 1 {
                assert!(findings.is_empty(), "the second scan must keep the binding");
                assert!(fixes.is_empty(), "the second scan must propose no edit");
            }
            crate::fixes::imports::apply_fixes(&fixes.try_into()?)?;
            let output = std::process::Command::new("rustc")
                .args(["--edition=2024", "--test", "--emit=metadata"])
                .arg(&path)
                .arg("-o")
                .arg(dir.path().join("fixture.rmeta"))
                .output()?;
            assert!(
                output.status.success(),
                "rewritten child reference must compile: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(std::fs::read_to_string(&path)?, text);
        }
        Ok(())
    }

    fn rewrite_fixture(text: &str) -> anyhow::Result<String> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("lib.rs");
        std::fs::write(&path, text)?;
        let sources = ParsedSources::default();
        let module_map = sources.module_map(dir.path());
        let (_, fixes) = super::scan_file(
            dir.path(),
            super::CrateSources {
                source_root: dir.path(),
                sources:     &sources,
            },
            &path,
            &module_map,
            &BTreeSet::new(),
        )?;
        crate::fixes::imports::apply_fixes(&fixes.try_into()?)?;
        let rewritten = std::fs::read_to_string(path)?;
        let syntax = syn::parse_file(&rewritten)?;
        for item in syntax.items {
            if let Item::Fn(function) = item {
                for statement in function.block.stmts {
                    if let Stmt::Macro(statement) = statement
                        && statement.mac.path.is_ident("inspect")
                    {
                        syn::parse2::<syn::Block>(statement.mac.tokens)?;
                    }
                }
            }
        }
        Ok(rewritten)
    }

    fn assert_scopes_rewritten(cases: &[(&str, &str)]) -> anyhow::Result<()> {
        assert_scopes_rewritten_below(
            "mod first { pub mod tools { pub fn run() {} pub fn other() {} } }\n\
             mod second { pub mod helpers { pub fn run() {} } pub mod tools {} }\n",
            cases,
        )
    }

    /// Each case has the text after `modules` and the expected text of the rewrite.
    fn assert_scopes_rewritten_below(modules: &str, cases: &[(&str, &str)]) -> anyhow::Result<()> {
        for (scopes, expected) in cases {
            assert_eq!(
                rewrite_fixture(&format!("{modules}{scopes}"))?,
                format!("{modules}{expected}")
            );
        }
        Ok(())
    }

    fn library_selection(root: &Path) -> Selection {
        fixture_analysis::fixture_selection(root, &["src/lib.rs"])
    }

    fn selection_with_tools(root: &Path) -> Selection {
        let mut selection = library_selection(root);
        for package in &mut selection.packages {
            package.dependency_names.insert(EXTERNAL_CRATE.to_string());
        }
        selection
    }

    /// Writes `files` in a package, applies the fixes of `scan_selection`, and returns the text
    /// of `USER_FILE`. That file does not declare `tools`, so each `tools` in it is a use.
    fn rewrite_user_file(
        files: &[(&str, &str)],
        select: impl FnOnce(&Path) -> Selection,
    ) -> anyhow::Result<String> {
        let dir = tempfile::tempdir()?;
        let root = std::fs::canonicalize(dir.path())?;
        for (file, text) in files {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().context("source directory")?)?;
            std::fs::write(path, text)?;
        }
        let selection = select(&root);
        let sources = ParsedSources::for_selection(&selection);
        let scan = super::scan_selection(&selection, &sources)?;
        crate::fixes::imports::apply_fixes(&scan.fixes)?;
        Ok(std::fs::read_to_string(root.join(USER_FILE))?)
    }

    /// The top-level import collides with `second::tools`, so it stays with its call. The
    /// import in `inner` has no collision.
    #[test]
    fn module_import_changes_only_the_scope_without_a_collision() -> anyhow::Result<()> {
        assert_scopes_rewritten(&[(
            "use crate::first::tools::run;\n\
             use crate::second::tools;\n\
             fn check() { run(); }\n\
             mod inner { use crate::first::tools::run; fn check() { run(); } }\n",
            "use crate::first::tools::run;\n\
             use crate::second::tools;\n\
             fn check() { run(); }\n\
             mod inner { use crate::first::tools; fn check() { tools::run(); } }\n",
        )])
    }

    /// The short path `tools::sub` found `second::tools` in the block (E0432).
    #[test]
    fn block_import_keeps_the_crate_path_of_a_child_module() -> anyhow::Result<()> {
        assert_scopes_rewritten(&[(
            "mod outer { pub mod tools { pub mod sub { pub fn run() {} } }\n\
             fn run() {}\n\
             fn check() { use crate::second::tools; use crate::outer::tools::sub::run; run(); } }\n",
            "mod outer { pub mod tools { pub mod sub { pub fn run() {} } }\n\
             fn run() {}\n\
             fn check() { use crate::second::tools; use crate::outer::tools::sub; sub::run(); } }\n",
        )])
    }

    /// A block cannot change the path of an import at the module or a `super` path.
    #[test]
    fn safe_short_module_paths_are_still_written() -> anyhow::Result<()> {
        assert_scopes_rewritten(&[
            (
                "mod outer { pub mod tools { pub mod sub { pub fn run() {} } }\n\
                 fn check() { run(); }\n\
                 use crate::outer::tools::sub::run; }\n",
                "mod outer { pub mod tools { pub mod sub { pub fn run() {} } }\n\
                 fn check() { sub::run(); }\n\
                 use tools::sub; }\n",
            ),
            (
                "mod outer { pub mod tools { pub mod sub { pub fn run() {} } }\n\
                 mod inner { fn check() { use crate::outer::tools::sub::run; run(); } } }\n",
                "mod outer { pub mod tools { pub mod sub { pub fn run() {} } }\n\
                 mod inner { fn check() { use super::tools::sub; sub::run(); } } }\n",
            ),
        ])
    }

    /// A call changed when an import in a different scope had its name (E0433).
    #[test]
    fn module_import_changes_calls_only_in_the_scope_of_the_import() -> anyhow::Result<()> {
        let inner = "mod inner { use crate::first::tools::run; fn check() { run(); } }\n";
        let rewritten_inner =
            "mod inner { use crate::first::tools; fn check() { tools::run(); } }\n";
        for top_import in [
            "pub(crate) use crate::first::tools::run;",
            "use crate::first::tools::{run, other};",
            "use crate::first::tools::other as run;",
        ] {
            let top_scope = format!("{top_import}\nfn check() {{ run(); }}\n");
            let scopes = format!("{top_scope}{inner}");
            let expected = format!("{top_scope}{rewritten_inner}");
            assert_scopes_rewritten(&[(scopes.as_str(), expected.as_str())])?;
        }
        assert_scopes_rewritten(&[
            (
                "fn check() { use crate::first::tools::run; run(); }\n\
                 fn other() { run(); }\n\
                 fn run() {}\n",
                "fn check() { use crate::first::tools; tools::run(); }\n\
                 fn other() { run(); }\n\
                 fn run() {}\n",
            ),
            // The parent of `inner` is one level up, not one level above the file.
            (
                "mod outer { pub fn run() {}\n\
                 mod inner {\nuse crate::outer::run;\nfn check() { run(); } } }\n",
                "mod outer { pub fn run() {}\n\
                 mod inner {\nfn check() { super::run(); } } }\n",
            ),
            // These calls find the top-level import through a block and through a glob.
            (
                "use crate::first::tools::run;\n\
                 fn check() { { run(); } }\n\
                 mod tests { use super::*; fn check() { run(); } }\n",
                "use crate::first::tools;\n\
                 fn check() { { tools::run(); } }\n\
                 mod tests { use super::*; fn check() { tools::run(); } }\n",
            ),
            // A local item and a local variable hide the top-level import. A nested function
            // does not see the variable.
            (
                "use crate::first::tools::run;\n\
                 fn check() { run(); let run = || {}; run(); fn nested() { run(); } }\n\
                 mod inner { fn run() {} fn check() { run(); } }\n",
                "use crate::first::tools;\n\
                 fn check() { tools::run(); let run = || {}; run(); fn nested() { tools::run(); } }\n\
                 mod inner { fn run() {} fn check() { run(); } }\n",
            ),
        ])
    }

    /// All calls of one name went to the module of only one import.
    #[test]
    fn module_import_uses_the_module_of_each_scope() -> anyhow::Result<()> {
        let gated_imports = "#[cfg(unix)]\nuse crate::first::tools::run;\n\
                             #[cfg(not(unix))]\nuse crate::second::helpers::run;\n\
                             fn check() { run(); }\n";
        let gated_import_and_item = "#[cfg(unix)]\nuse crate::first::tools::run;\n\
                                     #[cfg(not(unix))]\nfn run() {}\n\
                                     fn check() { run(); }\n";
        assert_scopes_rewritten(&[
            (
                "use crate::first::tools::run;\n\
                 fn check() { run(); }\n\
                 mod inner { use crate::second::helpers::run; fn check() { run(); } }\n",
                "use crate::first::tools;\n\
                 fn check() { tools::run(); }\n\
                 mod inner { use crate::second::helpers; fn check() { helpers::run(); } }\n",
            ),
            // One call cannot name the target of each configuration.
            (gated_imports, gated_imports),
            (gated_import_and_item, gated_import_and_item),
            // The module and the function share a name in different namespaces.
            (
                "mod run { pub fn run() {} }\n\
                 mod inner {\nuse crate::run;\nuse crate::run::run;\nfn check() { run(); } }\n",
                "mod run { pub fn run() {} }\n\
                 mod inner {\nuse crate::run;\nfn check() { run::run(); } }\n",
            ),
            // Both imports have the same gate, so each build has both or none.
            (
                "mod run { pub fn run() {} }\n\
                 mod inner {\n#[cfg(unix)]\nuse crate::run;\n\
                 #[cfg(unix)]\nuse crate::run::run;\nfn check() { run(); } }\n",
                "mod run { pub fn run() {} }\n\
                 mod inner {\n#[cfg(unix)]\nuse crate::run;\nfn check() { run::run(); } }\n",
            ),
        ])
    }

    /// The nearer module import hid the function import, so the call stayed while its import
    /// changed (E0423).
    #[test]
    fn module_import_looks_past_a_binding_that_is_not_a_function() -> anyhow::Result<()> {
        assert_scopes_rewritten(&[
            (
                "mod reconcile { pub fn reconcile() {} pub fn other() {} }\n\
                 mod outer {\n\
                 use crate::reconcile::reconcile;\n\
                 fn check() { reconcile(); }\n\
                 mod tests { use super::*; use crate::reconcile; fn check() { reconcile(); } }\n\
                 }\n",
                "mod reconcile { pub fn reconcile() {} pub fn other() {} }\n\
                 mod outer {\n\
                 use crate::reconcile;\n\
                 fn check() { reconcile::reconcile(); }\n\
                 mod tests { use super::*; use crate::reconcile; fn check() { reconcile::reconcile(); } }\n\
                 }\n",
            ),
            (
                "mod reconcile { pub fn reconcile() {} pub fn other() {} }\n\
                 mod outer {\n\
                 use crate::reconcile::reconcile;\n\
                 fn check() { use crate::reconcile; reconcile(); reconcile::other(); }\n\
                 }\n",
                "mod reconcile { pub fn reconcile() {} pub fn other() {} }\n\
                 mod outer {\n\
                 use crate::reconcile;\n\
                 fn check() { use crate::reconcile; reconcile::reconcile(); reconcile::other(); }\n\
                 }\n",
            ),
            // The glob brings in enum variants, not functions.
            (
                "use crate::first::tools::run;\n\
                 enum Choice { First }\n\
                 fn check() { use Choice::*; run(); }\n",
                "use crate::first::tools;\n\
                 enum Choice { First }\n\
                 fn check() { use Choice::*; tools::run(); }\n",
            ),
            // The nearer import names the module that the rewrite writes.
            (
                "use crate::first::tools::run;\n\
                 fn check() { use crate::first::tools; run(); tools::other(); }\n",
                "use crate::first::tools;\n\
                 fn check() { use crate::first::tools; tools::run(); tools::other(); }\n",
            ),
            // `drop_colliding_candidates` compares the block import with the imports of the file
            // scope, where `tools` names a different module. The import and its call stay.
            (
                "use crate::second::tools;\n\
                 fn check() { use crate::first::tools::run; run(); }\n",
                "use crate::second::tools;\n\
                 fn check() { use crate::first::tools::run; run(); }\n",
            ),
        ])
    }

    /// A nearer function that is not a candidate still owns the calls of its scope.
    #[test]
    fn module_import_stops_at_a_nearer_function() -> anyhow::Result<()> {
        for (scope, function_form) in [
            (
                "fn other() { use crate::first::tools::other as run; run(); }",
                "renamed",
            ),
            (
                "fn other() { use crate::second::helpers::{self, run}; run(); helpers::run(); }",
                "grouped",
            ),
            (
                "mod inner { pub use crate::second::helpers::run; fn other() { run(); } }",
                "public",
            ),
            (
                "mod inner { use super::*; unsafe extern \"C\" { fn run(); } \
                 fn other() { unsafe { run(); } } }",
                "foreign function",
            ),
            (
                "fn other() { unsafe extern \"C\" { static run: fn(); } unsafe { run(); } }",
                "foreign static",
            ),
        ] {
            let scopes =
                format!("use crate::first::tools::run;\nfn check() {{ run(); }}\n{scope}\n");
            let expected =
                format!("use crate::first::tools;\nfn check() {{ tools::run(); }}\n{scope}\n");
            assert_scopes_rewritten(&[(scopes.as_str(), expected.as_str())])
                .context(function_form)?;
        }
        Ok(())
    }

    /// Some calls can use a different binding than the import. The imports and all calls of the
    /// name stay.
    #[test]
    fn module_import_keeps_a_name_that_a_nearer_binding_can_change() -> anyhow::Result<()> {
        for scopes in [
            // `second::helpers` also has a `run`, and the glob of the block wins.
            "use crate::first::tools::run;\n\
             fn check() { run(); }\n\
             fn other() { use crate::second::helpers::*; run(); }\n",
            // The nearer binding is absent in some builds.
            "use crate::second::helpers::run;\n\
             fn check() { #[cfg(unix)] use crate::first::tools::run; run(); }\n",
            "use crate::first::tools::run;\n\
             fn check() { run(); }\n\
             mod inner { use super::*; #[cfg(unix)] fn run() {} fn check() { run(); } }\n",
            "use crate::first::tools::run;\n\
             fn check() { #[cfg(unix)] let run = || {}; run(); }\n",
            // The crate sources do not show what `std::mem` is.
            "mod memory { pub fn mem() {} }\n\
             use crate::memory::mem;\n\
             fn check() { use std::mem; mem(); }\n",
            // `reconcile::reconcile()` would name the module of the nearer import.
            "mod reconcile { pub fn reconcile() {} }\n\
             mod third { pub mod reconcile {} }\n\
             mod outer {\n\
             use crate::reconcile::reconcile;\n\
             fn check() { use crate::third::reconcile; reconcile(); }\n\
             }\n",
            // `tools::run()` in `other` would name `second::tools`.
            "use crate::first::tools::run;\n\
             fn check() { run(); }\n\
             fn other() { use crate::second::tools; run(); tools::help(); }\n",
            "use crate::first::tools::run;\n\
             fn check() { run(); }\n\
             fn other() { extern crate alloc as tools; run(); tools::vec::from_elem(1, 1); }\n",
            // A name that is not in snake case can be a module, also of a different crate.
            "use crate::first::tools::run;\n\
             mod Helpers { pub fn run() {} }\n\
             fn check() { use Helpers::*; run(); }\n",
            "use crate::first::tools::run;\n\
             fn check() { use windows::Win32::WinSock::*; run(); }\n",
            // The variant is a function too.
            "use crate::first::tools::run;\n\
             enum Choice { run(u8) }\n\
             fn check() { use Choice::*; run(1); }\n",
        ] {
            assert_scopes_rewritten(&[(scopes, scopes)])?;
        }
        Ok(())
    }

    /// `tools::run()` would name `second::tools`, which the block imports.
    #[test]
    fn inline_call_keeps_its_path_near_an_import_of_a_different_module() -> anyhow::Result<()> {
        let scopes = "use crate::second::helpers;\n\
                      fn check() { use crate::second::tools; \
                      crate::first::tools::run(); tools::help(); }\n";
        assert_scopes_rewritten(&[(scopes, scopes)])
    }

    /// The glob of the block brings in `second::tools`.
    #[test]
    fn inline_call_keeps_its_path_near_a_glob_with_a_different_module() -> anyhow::Result<()> {
        let scopes = "use crate::second::helpers;\n\
                      fn check() { use crate::second::*; \
                      crate::first::tools::run(); tools::help(); }\n";
        assert_scopes_rewritten(&[(scopes, scopes)])
    }

    /// `tools::run()` would name `second::tools` only in the builds that have the import.
    #[test]
    fn inline_call_keeps_its_path_near_a_gated_import() -> anyhow::Result<()> {
        let scopes = "use crate::second::helpers;\n\
                      fn check() { #[cfg(unix)] use crate::second::tools; \
                      crate::first::tools::run(); }\n";
        assert_scopes_rewritten(&[(scopes, scopes)])
    }

    /// The import of `second::tools` in `check` does not stop the change in `other`.
    #[test]
    fn inline_call_is_shortened_where_no_nearer_name_exists() -> anyhow::Result<()> {
        assert_scopes_rewritten(&[(
            "use crate::second::helpers;\n\
             fn check() { use crate::second::tools; crate::first::tools::run(); tools::help(); }\n\
             fn other() { crate::first::tools::run(); }\n",
            "use crate::second::helpers;\n\
             use crate::first::tools;\n\
             fn check() { use crate::second::tools; crate::first::tools::run(); tools::help(); }\n\
             fn other() { tools::run(); }\n",
        )])
    }

    #[test]
    fn inline_call_in_a_signature_is_shortened() -> anyhow::Result<()> {
        assert_scopes_rewritten(&[(
            "use crate::second::helpers;\n\
             fn check(_: [u8; crate::first::tools::run()]) {}\n",
            "use crate::second::helpers;\n\
             use crate::first::tools;\n\
             fn check(_: [u8; tools::run()]) {}\n",
        )])
    }

    /// The import of the file stays. The call in the signature of `size` must change with the
    /// import in `other`, or it would use the import of the file.
    #[test]
    fn call_in_a_signature_changes_with_its_import() -> anyhow::Result<()> {
        assert_scopes_rewritten(&[(
            "use crate::first::tools::run;\n\
             fn check() { use crate::second::tools; run(); tools::help(); }\n\
             fn other() { use crate::second::helpers::run; fn size(_: [u8; run()]) {} }\n",
            "use crate::first::tools::run;\n\
             fn check() { use crate::second::tools; run(); tools::help(); }\n\
             fn other() { use crate::second::helpers; fn size(_: [u8; helpers::run()]) {} }\n",
        )])
    }

    #[test]
    fn call_in_a_type_or_a_pattern_changes_with_its_import() -> anyhow::Result<()> {
        for scope in [
            "fn check() -> [u8; run()] { [0] }",
            "trait Size { fn size(_: [u8; run()]); fn other(_: [u8; run()]) {} }",
            "impl Row { fn size(_: [u8; run()]) {} }",
            "fn check() { let row: [u8; run()] = [0]; }",
            "fn check() { let row = |_: [u8; run()]| -> [u8; run()] { [0] }; }",
            "fn check() { size::<{ run() }>(); }",
            "fn check() { <[u8; run()]>::default(); }",
            "fn check() { if let Row::<{ run() }>(_) = row() {} }",
            "fn check() { for Row::<{ run() }>(_) in rows() {} }",
            "fn check() { match row() { Row::<{ run() }>(_) if run() == 1 => {}, _ => {} } }",
        ] {
            let scopes = format!("use crate::first::tools::run;\n{scope}\n");
            let expected = format!(
                "use crate::first::tools;\n{}\n",
                scope.replace("run()", "tools::run()")
            );
            assert_scopes_rewritten(&[(scopes.as_str(), expected.as_str())]).context(scope)?;
        }
        Ok(())
    }

    /// The parameter hides the import in the body, but not in the signature.
    #[test]
    fn parameter_does_not_hide_an_import_in_its_signature() -> anyhow::Result<()> {
        assert_scopes_rewritten(&[(
            "use crate::first::tools::run;\n\
             fn check(run: [u8; run()]) -> [u8; run()] { run }\n\
             fn other() { let size = |run: [u8; run()]| run; }\n",
            "use crate::first::tools;\n\
             fn check(run: [u8; tools::run()]) -> [u8; tools::run()] { run }\n\
             fn other() { let size = |run: [u8; tools::run()]| run; }\n",
        )])
    }

    #[test]
    fn const_parameter_hides_an_import_in_its_item() -> anyhow::Result<()> {
        for scope in [
            "fn check<const run: usize>(_: [u8; run]) -> usize { run }",
            "struct Row<const run: usize>([u8; run]);",
            "impl<const run: usize> Row<run> { fn size(_: [u8; run]) -> usize { run } }",
            "impl Row { fn size<const run: usize>(_: [u8; run]) -> usize { run } }",
            "trait Size { fn size<const run: usize>(_: [u8; run]); }",
        ] {
            let scopes =
                format!("use crate::first::tools::run;\nfn other() {{ run(); }}\n{scope}\n");
            let expected =
                format!("use crate::first::tools;\nfn other() {{ tools::run(); }}\n{scope}\n");
            assert_scopes_rewritten(&[(scopes.as_str(), expected.as_str())]).context(scope)?;
        }
        Ok(())
    }

    /// `tools::run()` would name the type parameter.
    #[test]
    fn type_parameter_with_the_module_name_keeps_the_import() -> anyhow::Result<()> {
        let scopes = "use crate::first::tools::run;\n\
                      fn check<tools>(_: tools) { run(); }\n";
        assert_scopes_rewritten(&[(scopes, scopes)])
    }

    /// `syn` does not parse the macro of a pattern or the item with no body.
    #[test]
    fn name_in_unparsed_tokens_keeps_the_import() -> anyhow::Result<()> {
        for scopes in [
            "use crate::first::tools::run;\n\
             fn check() { run(); let bind!(run) = 1; }\n",
            "use crate::first::tools::run;\n\
             fn check() { run(); }\n\
             fn size(_: [u8; run()]);\n",
        ] {
            assert_scopes_rewritten(&[(scopes, scopes)])?;
        }
        Ok(())
    }

    /// The import in the inner block of `check` stays with its call. The import of the file has
    /// the same function name and changes with the call in `other`.
    #[test]
    fn kept_block_import_does_not_stop_the_import_of_the_file() -> anyhow::Result<()> {
        assert_scopes_rewritten(&[(
            "use crate::first::tools::run;\n\
             fn other() { run(); }\n\
             fn check() { use crate::second::tools; \
             { use crate::first::tools::run; run(); tools::help(); } }\n",
            "use crate::first::tools;\n\
             fn other() { tools::run(); }\n\
             fn check() { use crate::second::tools; \
             { use crate::first::tools::run; run(); tools::help(); } }\n",
        )])
    }

    /// `tools::run()` in `check` would name `second::tools`, so the import of the file stays with
    /// both of its calls. The import in `inner` changes with its call.
    #[test]
    fn kept_file_import_does_not_stop_the_import_of_a_child() -> anyhow::Result<()> {
        assert_scopes_rewritten(&[(
            "use crate::first::tools::run;\n\
             fn other() { run(); }\n\
             fn check() { use crate::second::tools; run(); tools::help(); }\n\
             mod inner { use crate::second::helpers::run; fn check() { run(); } }\n",
            "use crate::first::tools::run;\n\
             fn other() { run(); }\n\
             fn check() { use crate::second::tools; run(); tools::help(); }\n\
             mod inner { use crate::second::helpers; fn check() { helpers::run(); } }\n",
        )])
    }

    /// An import of `first::tools` in the inner block would change the module of `tools::help()`.
    #[test]
    fn block_import_does_not_hide_a_module_of_an_outer_block() -> anyhow::Result<()> {
        let scopes = "fn check() { use crate::second::tools; \
                      { use crate::first::tools::run; run(); tools::help(); } }\n";
        assert_scopes_rewritten(&[(scopes, scopes)])
    }

    /// The import has no call, but its module name would still hide `second::tools`.
    #[test]
    fn block_import_without_a_call_does_not_hide_an_outer_module() -> anyhow::Result<()> {
        let scopes = "fn check() { use crate::second::tools; \
                      { use crate::first::tools::run; tools::help(); } }\n";
        assert_scopes_rewritten(&[(scopes, scopes)])
    }

    /// An import of `first::tools` would win over `second::tools` from the glob.
    #[test]
    fn block_import_does_not_hide_a_module_from_a_glob_of_its_block() -> anyhow::Result<()> {
        let scopes = "fn check() { use crate::first::tools::run; use crate::second::*; \
                      run(); tools::help(); }\n";
        assert_scopes_rewritten(&[(scopes, scopes)])
    }

    /// The outer block has no `tools`.
    #[test]
    fn block_import_changes_when_the_outer_block_has_no_such_name() -> anyhow::Result<()> {
        assert_scopes_rewritten(&[(
            "fn check() { use crate::second::helpers; \
             { use crate::first::tools::run; run(); helpers::run(); } }\n",
            "fn check() { use crate::second::helpers; \
             { use crate::first::tools; tools::run(); helpers::run(); } }\n",
        )])
    }

    /// Both blocks give `tools` the same module.
    #[test]
    fn block_import_changes_when_the_outer_block_has_the_same_module() -> anyhow::Result<()> {
        assert_scopes_rewritten(&[(
            "fn check() { use crate::first::tools; \
             { use crate::first::tools::run; run(); tools::other(); } }\n",
            "fn check() { use crate::first::tools; \
             { use crate::first::tools; tools::run(); tools::other(); } }\n",
        )])
    }

    /// Two imports would give the block the name `tools` (E0252).
    #[test]
    fn block_import_does_not_repeat_the_name_of_a_later_import() -> anyhow::Result<()> {
        let scopes = "fn check() { use crate::first::tools::run; use crate::second::tools; \
                      run(); }\n";
        assert_scopes_rewritten(&[(scopes, scopes)])
    }

    /// An import and a module would give the block the name `tools` (E0255).
    #[test]
    fn block_import_does_not_repeat_the_name_of_a_module_in_its_block() -> anyhow::Result<()> {
        let scopes = "fn check() { use crate::first::tools::run; mod tools {} run(); }\n";
        assert_scopes_rewritten(&[(scopes, scopes)])
    }

    /// Two imports would give the block the name `tools` (E0252).
    #[test]
    fn block_import_does_not_repeat_the_name_of_an_earlier_import() -> anyhow::Result<()> {
        let scopes = "fn check() { use crate::second::tools; use crate::first::tools::run; \
                      run(); }\n";
        assert_scopes_rewritten(&[(scopes, scopes)])
    }

    /// The block already imports the module, so the function import goes away.
    #[test]
    fn block_import_joins_an_import_of_the_same_module() -> anyhow::Result<()> {
        assert_scopes_rewritten(&[(
            "fn check() {\n\
             use crate::first::tools::run;\n\
             use crate::first::tools;\n\
             run(); tools::other(); }\n",
            "fn check() {\n\
             use crate::first::tools;\n\
             tools::run(); tools::other(); }\n",
        )])
    }

    /// `super::*` in the block reaches `second::helpers::run` through the glob of the file.
    #[test]
    fn block_glob_counts_an_unknown_glob_of_the_module_it_reaches() -> anyhow::Result<()> {
        let scopes = "use crate::second::helpers::*;\n\
                      mod inner { use crate::first::tools::run; \
                      fn check() { use super::*; run(); } }\n";
        assert_scopes_rewritten(&[(scopes, scopes)])
    }

    /// The glob of the file has a path of one name, `helpers`.
    #[test]
    fn block_glob_counts_a_glob_with_one_name_of_the_module_it_reaches() -> anyhow::Result<()> {
        let scopes = "mod helpers { pub fn run() {} }\n\
                      use helpers::*;\n\
                      mod inner { use crate::first::tools::run; \
                      fn check() { use super::*; run(); } }\n";
        assert_scopes_rewritten(&[(scopes, scopes)])
    }

    /// No glob in `inner` reaches the glob of the file.
    #[test]
    fn unknown_glob_of_a_module_does_not_stop_repairs_in_its_child() -> anyhow::Result<()> {
        assert_scopes_rewritten(&[(
            "use crate::second::helpers::*;\n\
             mod inner { use crate::first::tools::run; fn check() { run(); } }\n",
            "use crate::second::helpers::*;\n\
             mod inner { use crate::first::tools; fn check() { tools::run(); } }\n",
        )])
    }

    /// The glob of the file brings in enum variants, not functions.
    #[test]
    fn enum_glob_of_a_module_does_not_stop_repairs_below_a_block_glob() -> anyhow::Result<()> {
        assert_scopes_rewritten(&[(
            "enum Choice { First }\n\
             use Choice::*;\n\
             mod inner { use crate::first::tools::run; fn check() { use super::*; run(); } }\n",
            "enum Choice { First }\n\
             use Choice::*;\n\
             mod inner { use crate::first::tools; fn check() { use super::*; tools::run(); } }\n",
        )])
    }

    /// An import of `first::tools` in the block also binds the function `first::tools`, so
    /// `tools()` would call that function.
    #[test]
    fn block_import_does_not_hide_a_function_of_the_file() -> anyhow::Result<()> {
        assert_scopes_rewritten_below(
            MODULES_WITH_A_FUNCTION,
            &[(BLOCK_IMPORT_NEAR_A_FUNCTION, BLOCK_IMPORT_NEAR_A_FUNCTION)],
        )
    }

    /// `tools()` would call the function `first::tools`, not the parameter.
    #[test]
    fn block_import_does_not_hide_a_parameter() -> anyhow::Result<()> {
        let scopes = "fn check(tools: fn()) { use crate::first::tools::run; tools(); }\n";
        assert_scopes_rewritten_below(MODULES_WITH_A_FUNCTION, &[(scopes, scopes)])
    }

    /// The import and the function would both give the file a value `tools` (E0255).
    #[test]
    fn module_import_does_not_repeat_the_name_of_a_function() -> anyhow::Result<()> {
        let scopes = "use crate::first::tools::run;\n\
                      fn tools() {}\n\
                      fn check() { run(); }\n";
        assert_scopes_rewritten_below(MODULES_WITH_A_FUNCTION, &[(scopes, scopes)])
    }

    /// The new import of the file would repeat the name of the function (E0255).
    #[test]
    fn inline_call_keeps_its_path_near_a_function_with_the_module_name() -> anyhow::Result<()> {
        let scopes = "fn tools() {}\n\
                      fn check() { crate::first::tools::run(); }\n";
        assert_scopes_rewritten_below(MODULES_WITH_A_FUNCTION, &[(scopes, scopes)])
    }

    /// `first` gets the function `tools` from a group of a `pub use`.
    #[test]
    fn block_import_stays_when_a_grouped_reexport_supplies_its_module_name() -> anyhow::Result<()> {
        assert_scopes_rewritten_below(
            "mod other { pub fn help() {} pub fn tools() {} }\n\
             mod first { pub mod tools { pub fn run() {} } pub use crate::other::{help, tools}; }\n",
            &[(BLOCK_IMPORT_NEAR_A_FUNCTION, BLOCK_IMPORT_NEAR_A_FUNCTION)],
        )
    }

    /// `first` gets the function `tools` from the glob of `other`.
    #[test]
    fn block_import_stays_when_a_glob_of_the_parent_supplies_its_module_name() -> anyhow::Result<()>
    {
        assert_scopes_rewritten_below(
            "mod other { pub fn tools() {} }\n\
             mod first { pub mod tools { pub fn run() {} } pub use crate::other::*; }\n",
            &[(BLOCK_IMPORT_NEAR_A_FUNCTION, BLOCK_IMPORT_NEAR_A_FUNCTION)],
        )
    }

    /// The crate sources do not show which names the macro call and the glob give to `first`.
    #[test]
    fn block_import_stays_when_its_parent_can_supply_an_unknown_name() -> anyhow::Result<()> {
        for modules in [
            "macro_rules! make { ($name:ident) => { pub fn $name() {} }; }\n\
             mod first { pub mod tools { pub fn run() {} } make!(tools); }\n",
            "mod first { pub mod tools { pub fn run() {} } pub use std::fmt::*; }\n",
        ] {
            assert_scopes_rewritten_below(
                modules,
                &[(BLOCK_IMPORT_NEAR_A_FUNCTION, BLOCK_IMPORT_NEAR_A_FUNCTION)],
            )?;
        }
        Ok(())
    }

    /// The import that the rewrite removes is the only value `tools` of the file.
    #[test]
    fn import_changes_when_the_function_has_the_name_of_its_module() -> anyhow::Result<()> {
        assert_scopes_rewritten_below(
            "mod first { pub mod tools { pub fn tools() {} } pub use tools::tools; }\n",
            &[(
                "use crate::first::tools::tools;\nfn check() { tools(); }\n",
                "use crate::first::tools;\nfn check() { tools::tools(); }\n",
            )],
        )
    }

    /// `first` has no value `tools`, so the import and the function use different namespaces.
    #[test]
    fn import_changes_near_a_function_when_the_module_name_is_only_a_module() -> anyhow::Result<()>
    {
        assert_scopes_rewritten(&[(
            "use crate::first::tools::run;\n\
             fn tools() {}\n\
             fn check() { run(); tools(); }\n",
            "use crate::first::tools;\n\
             fn tools() {}\n\
             fn check() { tools::run(); tools(); }\n",
        )])
    }

    /// The first glob supplies no `tools`. The second glob is private, so the import does not bind
    /// the function that it supplies.
    #[test]
    fn import_changes_when_no_glob_of_the_parent_supplies_its_module_name() -> anyhow::Result<()> {
        for modules in [
            "mod other { pub fn help() {} }\n\
             mod first { pub mod tools { pub fn run() {} } pub use crate::other::*; }\n",
            "mod other { pub fn tools() {} }\n\
             mod first { pub mod tools { pub fn run() {} } use crate::other::*; }\n",
        ] {
            assert_scopes_rewritten_below(
                modules,
                &[(
                    BLOCK_IMPORT_NEAR_A_FUNCTION,
                    REWRITTEN_BLOCK_IMPORT_NEAR_A_FUNCTION,
                )],
            )?;
        }
        Ok(())
    }

    /// `tools()` in the child calls `own::tools`. A new import of `first::tools` would hide the
    /// glob, and the child would call the function `first::tools`.
    #[test]
    fn import_stays_when_a_glob_of_the_file_supplies_a_function_to_a_child_file()
    -> anyhow::Result<()> {
        let user = "mod child;\n\
                    use crate::own::*;\n\
                    use crate::first::tools::run;\n\
                    fn check() { run(); }\n";
        let rewritten = rewrite_user_file(
            &[
                ("src/lib.rs", "mod first;\nmod own;\nmod user;\n"),
                FIRST_FILE_WITH_A_FUNCTION,
                OWN_FILE,
                (USER_FILE, user),
                (CHILD_FILE, "use super::*;\nfn other() { tools(); }\n"),
            ],
            library_selection,
        )?;
        assert_eq!(rewritten, user);
        Ok(())
    }

    /// The child names the glob binding of the file by path, without a glob of its own.
    #[test]
    fn import_stays_when_a_child_file_names_a_glob_binding_by_path() -> anyhow::Result<()> {
        let user = "mod child;\n\
                    use crate::own::*;\n\
                    use crate::second::*;\n\
                    use crate::first::tools::run;\n\
                    fn check() { run(); }\n";
        for (first, child) in [
            (
                FIRST_FILE_WITH_A_FUNCTION,
                "fn other() { super::tools(); }\n",
            ),
            (
                FIRST_FILE_WITH_A_FUNCTION,
                "use super::tools;\nfn other() { tools(); }\n",
            ),
            (FIRST_FILE, "fn other() { super::tools::help(); }\n"),
        ] {
            let rewritten = rewrite_user_file(
                &[
                    (
                        "src/lib.rs",
                        "mod first;\nmod own;\nmod second;\nmod user;\n",
                    ),
                    first,
                    OWN_FILE,
                    SECOND_FILE,
                    (USER_FILE, user),
                    (CHILD_FILE, child),
                ],
                library_selection,
            )?;
            assert_eq!(rewritten, user, "{child}");
        }
        Ok(())
    }

    /// `tools()` in the child calls the function of `src/lib.rs` through two globs.
    #[test]
    fn import_stays_when_a_super_glob_of_the_file_supplies_a_function_to_a_child_file()
    -> anyhow::Result<()> {
        let user = "mod child;\n\
                    use super::*;\n\
                    use crate::first::tools::run;\n\
                    fn check() { run(); }\n";
        let rewritten = rewrite_user_file(
            &[
                ("src/lib.rs", "mod first;\nmod user;\nfn tools() {}\n"),
                FIRST_FILE_WITH_A_FUNCTION,
                (USER_FILE, user),
                (CHILD_FILE, "use super::*;\nfn other() { tools(); }\n"),
            ],
            library_selection,
        )?;
        assert_eq!(rewritten, user);
        Ok(())
    }

    /// `tools()` in the child calls its own function, and `first` supplies no value `tools`.
    #[test]
    fn import_changes_near_an_unknown_glob_when_its_parent_supplies_no_value() -> anyhow::Result<()>
    {
        let rewritten = rewrite_user_file(
            &[
                ("src/lib.rs", "mod first;\nmod user;\n"),
                FIRST_FILE,
                (
                    USER_FILE,
                    "mod child;\n\
                     use std::fmt::*;\n\
                     use crate::first::tools::run;\n\
                     fn check() { run(); }\n",
                ),
                (
                    CHILD_FILE,
                    "use super::*;\nfn tools() {}\nfn other() { tools(); }\n",
                ),
            ],
            library_selection,
        )?;
        assert_eq!(
            rewritten,
            "mod child;\n\
             use std::fmt::*;\n\
             use crate::first::tools;\n\
             fn check() { tools::run(); }\n"
        );
        Ok(())
    }

    /// The call `tools()` is in the file with the glob, so `ModuleImports::collides` finds it.
    #[test]
    fn import_stays_when_a_glob_of_the_file_supplies_a_function_that_the_file_calls()
    -> anyhow::Result<()> {
        for glob in ["use crate::own::*;", "use super::*;"] {
            let user = format!(
                "{glob}\nuse crate::first::tools::run;\nfn check() {{ run(); tools(); }}\n"
            );
            let rewritten = rewrite_user_file(
                &[
                    (
                        "src/lib.rs",
                        "mod first;\nmod own;\nmod user;\nfn tools() {}\n",
                    ),
                    FIRST_FILE_WITH_A_FUNCTION,
                    OWN_FILE,
                    (USER_FILE, user.as_str()),
                ],
                library_selection,
            )?;
            assert_eq!(rewritten, user);
        }
        Ok(())
    }

    /// The `let` in the guard binds `run` in the first arm. The second arm uses the import.
    #[test]
    fn match_guard_binding_hides_an_import_in_its_arm() -> anyhow::Result<()> {
        assert_scopes_rewritten(&[(
            "use crate::first::tools::run;\n\
             fn check(value: Option<fn()>) { match Some(value) { \
             Some(value) if let Some(run) = value => run(), _ => run() } }\n",
            "use crate::first::tools;\n\
             fn check(value: Option<fn()>) { match Some(value) { \
             Some(value) if let Some(run) = value => run(), _ => tools::run() } }\n",
        )])
    }

    /// Both globs of `inner` would supply a module `tools` (E0659).
    #[test]
    fn import_stays_when_two_globs_of_a_child_supply_its_module_name() -> anyhow::Result<()> {
        let scopes = "use crate::first::tools::run;\n\
                      mod inner { use super::*; use crate::second::*; fn check() { run(); } }\n";
        assert_scopes_rewritten(&[(scopes, scopes)])
    }

    /// The call names `real::tools` through a re-export, and both globs supply that module.
    #[test]
    fn inline_call_is_shortened_when_two_globs_of_a_child_supply_its_module() -> anyhow::Result<()>
    {
        assert_scopes_rewritten_below(
            "mod real { pub mod tools { pub fn run() {} } }\n\
             mod facade { pub mod helpers {} pub use crate::real::tools; }\n",
            &[(
                "use crate::facade::helpers;\n\
                 fn check() { crate::facade::tools::run(); }\n\
                 mod inner { use super::*; use crate::facade::*; }\n",
                "use crate::facade::helpers;\n\
                 use crate::facade::tools;\n\
                 fn check() { tools::run(); }\n\
                 mod inner { use super::*; use crate::facade::*; }\n",
            )],
        )
    }

    /// The new import of the file would make `tools::help()` in `inner` ambiguous (E0659).
    #[test]
    fn inline_call_keeps_its_path_when_two_globs_of_a_child_supply_its_module_name()
    -> anyhow::Result<()> {
        let scopes = "fn check() { crate::first::tools::run(); }\n\
                      mod inner { use super::*; use crate::second::*; \
                      fn other() { tools::help(); } }\n";
        assert_scopes_rewritten(&[(scopes, scopes)])
    }

    /// The new import also binds the function `first::tools`, so `tools()` in `inner` would be
    /// ambiguous (E0659).
    #[test]
    fn import_stays_when_a_second_glob_of_a_child_supplies_a_function() -> anyhow::Result<()> {
        let scopes = "mod own { pub fn tools() {} }\n\
                      use crate::first::tools::run;\n\
                      fn check() { run(); }\n\
                      mod inner { use super::*; use crate::own::*; fn other() { tools(); } }\n";
        assert_scopes_rewritten_below(MODULES_WITH_A_FUNCTION, &[(scopes, scopes)])
    }

    /// The two globs are in `child`, and only its child module uses the name (E0659).
    #[test]
    fn import_stays_when_a_grandchild_file_uses_two_globs_of_a_child_file() -> anyhow::Result<()> {
        let user = "mod child;\n\
                    use crate::first::tools::run;\n\
                    fn check() { run(); }\n";
        let rewritten = rewrite_user_file(
            &[
                ("src/lib.rs", "mod first;\nmod second;\nmod user;\n"),
                FIRST_FILE,
                SECOND_FILE,
                (USER_FILE, user),
                (
                    CHILD_FILE,
                    "mod grandchild;\nuse super::*;\nuse crate::second::*;\n",
                ),
                (
                    "src/user/child/grandchild.rs",
                    "use super::*;\nfn other() { tools::help(); }\n",
                ),
            ],
            library_selection,
        )?;
        assert_eq!(rewritten, user);
        Ok(())
    }

    /// A glob also supplies the modules of a grouped or glob `pub use`.
    #[test]
    fn import_stays_when_a_glob_supplies_a_reexported_module_to_a_child_file() -> anyhow::Result<()>
    {
        let user = "mod child;\n\
                    use crate::second::*;\n\
                    use crate::first::tools::run;\n\
                    fn check() { run(); }\n";
        for second in [
            "pub use crate::real::{helpers, tools};\n",
            "pub use crate::real::*;\n",
        ] {
            let rewritten = rewrite_user_file(
                &[
                    (
                        "src/lib.rs",
                        "mod first;\nmod real;\nmod second;\nmod user;\n",
                    ),
                    FIRST_FILE,
                    (
                        "src/real.rs",
                        "pub mod helpers {}\npub mod tools { pub fn help() {} }\n",
                    ),
                    ("src/second.rs", second),
                    (USER_FILE, user),
                    (CHILD_FILE, "use super::*;\nfn other() { tools::help(); }\n"),
                ],
                library_selection,
            )?;
            assert_eq!(rewritten, user, "{second}");
        }
        Ok(())
    }

    /// The new import would make `tools::help()` in the child file ambiguous (E0659).
    #[test]
    fn import_stays_when_two_globs_of_a_child_file_supply_its_module_name() -> anyhow::Result<()> {
        let user = "mod child;\n\
                    use crate::first::tools::run;\n\
                    fn check() { run(); }\n";
        let rewritten = rewrite_user_file(
            &[
                ("src/lib.rs", "mod first;\nmod second;\nmod user;\n"),
                FIRST_FILE,
                SECOND_FILE,
                (USER_FILE, user),
                (
                    CHILD_FILE,
                    "use super::*;\nuse crate::second::*;\nfn other() { tools::help(); }\n",
                ),
            ],
            library_selection,
        )?;
        assert_eq!(rewritten, user);
        Ok(())
    }

    /// `tools::help()` in the child calls `second::tools::help`. A new import of `first::tools`
    /// would hide the glob of the file, and the child would call `first::tools::help`.
    #[test]
    fn import_stays_when_a_glob_of_the_file_supplies_a_module_to_a_child_file() -> anyhow::Result<()>
    {
        let user = "mod child;\n\
                    use crate::second::*;\n\
                    use crate::first::tools::run;\n\
                    fn check() { run(); }\n";
        let rewritten = rewrite_user_file(
            &[
                ("src/lib.rs", "mod first;\nmod second;\nmod user;\n"),
                FIRST_FILE,
                SECOND_FILE,
                (USER_FILE, user),
                (CHILD_FILE, "use super::*;\nfn other() { tools::help(); }\n"),
            ],
            library_selection,
        )?;
        assert_eq!(rewritten, user);
        Ok(())
    }

    /// In the first case, the second glob is unknown. In the second case, it supplies the same
    /// module as the new import.
    #[test]
    fn import_changes_when_the_second_glob_has_no_different_module() -> anyhow::Result<()> {
        for glob in ["use std::fmt::*;", "use crate::first::*;"] {
            let scopes = format!(
                "use crate::first::tools::run;\n\
                 mod inner {{ use super::*; {glob} fn check() {{ run(); }} }}\n"
            );
            let expected = format!(
                "use crate::first::tools;\n\
                 mod inner {{ use super::*; {glob} fn check() {{ tools::run(); }} }}\n"
            );
            assert_scopes_rewritten(&[(scopes.as_str(), expected.as_str())]).context(glob)?;
        }
        Ok(())
    }

    /// `tools::help()` calls the external crate. A new import would hide the crate.
    #[test]
    fn import_does_not_hide_an_external_crate() -> anyhow::Result<()> {
        let user = "use crate::first::tools::run;\nfn check() { run(); tools::help(); }\n";
        let rewritten = rewrite_user_file(
            &[
                ("src/lib.rs", "mod first;\nmod user;\n"),
                FIRST_FILE,
                (USER_FILE, user),
            ],
            selection_with_tools,
        )?;
        assert_eq!(rewritten, user);
        Ok(())
    }

    /// The import that a shorter call needs would hide the external crate.
    #[test]
    fn inline_call_does_not_hide_an_external_crate() -> anyhow::Result<()> {
        let user = "fn check() { crate::first::tools::run(); tools::help(); }\n";
        let rewritten = rewrite_user_file(
            &[
                ("src/lib.rs", "mod first;\nmod user;\n"),
                FIRST_FILE,
                (USER_FILE, user),
            ],
            selection_with_tools,
        )?;
        assert_eq!(rewritten, user);
        Ok(())
    }

    /// Each package has the crate `core` without a dependency.
    #[test]
    fn import_does_not_hide_the_core_crate() -> anyhow::Result<()> {
        let user = "use crate::first::core::run;\nfn check() { run(); core::mem::drop(1); }\n";
        let rewritten = rewrite_user_file(
            &[
                ("src/lib.rs", "mod first;\nmod user;\n"),
                ("src/first.rs", "pub mod core { pub fn run() {} }\n"),
                (USER_FILE, user),
            ],
            library_selection,
        )?;
        assert_eq!(rewritten, user);
        Ok(())
    }

    /// The glob of the child file would bring in the new import, which hides the external crate.
    #[test]
    fn import_does_not_hide_an_external_crate_in_a_child_file() -> anyhow::Result<()> {
        let user = "mod child;\n\
                    use crate::first::tools::run;\n\
                    fn check() { run(); }\n";
        let rewritten = rewrite_user_file(
            &[
                ("src/lib.rs", "mod first;\nmod user;\n"),
                FIRST_FILE,
                (USER_FILE, user),
                (CHILD_FILE, "use super::*;\nfn other() { tools::help(); }\n"),
            ],
            selection_with_tools,
        )?;
        assert_eq!(rewritten, user);
        Ok(())
    }

    /// The file already imports the module, so the child uses it and not the external crate.
    #[test]
    fn import_joins_the_same_module_that_a_child_file_uses() -> anyhow::Result<()> {
        let rewritten = rewrite_user_file(
            &[
                ("src/lib.rs", "mod first;\nmod user;\n"),
                FIRST_FILE,
                (
                    USER_FILE,
                    "mod child;\n\
                     use crate::first::tools::run;\n\
                     use crate::first::tools;\n\
                     fn check() { run(); }\n",
                ),
                (CHILD_FILE, "use super::*;\nfn other() { tools::help(); }\n"),
            ],
            selection_with_tools,
        )?;
        assert_eq!(
            rewritten,
            "mod child;\nuse crate::first::tools;\nfn check() { tools::run(); }\n"
        );
        Ok(())
    }

    /// The library of a package is an external crate for its binary.
    #[test]
    fn import_does_not_hide_the_library_of_its_package() -> anyhow::Result<()> {
        let user = "use crate::first::tools::run;\nfn check() { run(); tools::help(); }\n";
        let rewritten = rewrite_user_file(
            &[
                ("src/lib.rs", "pub fn help() {}\n"),
                ("src/main.rs", "mod first;\nmod user;\nfn main() {}\n"),
                FIRST_FILE,
                (USER_FILE, user),
            ],
            |root| {
                let mut selection =
                    fixture_analysis::fixture_selection(root, &["src/lib.rs", "src/main.rs"]);
                let targets = &mut selection.packages[0].targets;
                targets[0].name = EXTERNAL_CRATE.to_string();
                targets[1].kind = vec![CARGO_TARGET_KIND_BIN.to_string()];
                targets[1].crate_types = vec![CARGO_TARGET_KIND_BIN.to_string()];
                selection
            },
        )?;
        assert_eq!(rewritten, user);
        Ok(())
    }

    /// A dependency with the name of the module does not stop the change alone.
    #[test]
    fn import_changes_when_the_file_does_not_use_the_external_crate() -> anyhow::Result<()> {
        let rewritten = rewrite_user_file(
            &[
                ("src/lib.rs", "mod first;\nmod user;\n"),
                FIRST_FILE,
                (
                    USER_FILE,
                    "use crate::first::tools::run;\nfn check() { run(); }\n",
                ),
            ],
            selection_with_tools,
        )?;
        assert_eq!(
            rewritten,
            "use crate::first::tools;\nfn check() { tools::run(); }\n"
        );
        Ok(())
    }

    /// The module import of the file already hides the external crate.
    #[test]
    fn import_joins_the_same_module_near_an_external_crate() -> anyhow::Result<()> {
        let rewritten = rewrite_user_file(
            &[
                ("src/lib.rs", "mod first;\nmod user;\n"),
                FIRST_FILE,
                (
                    USER_FILE,
                    "use crate::first::tools::run;\n\
                     use crate::first::tools;\n\
                     fn check() { run(); tools::help(); }\n",
                ),
            ],
            selection_with_tools,
        )?;
        assert_eq!(
            rewritten,
            "use crate::first::tools;\nfn check() { tools::run(); tools::help(); }\n"
        );
        Ok(())
    }

    fn assert_field_import_preserved(body: &str) -> anyhow::Result<()> {
        let text = format!(
            "mod helpers {{ pub fn device() -> u8 {{ 1 }} }}\n\
             use crate::helpers::device;\n\
             struct State {{ device: u8 }}\n\
             fn check(input: State) {{ device(); {body} }}\n"
        );
        assert_eq!(rewrite_fixture(&text)?, text);
        Ok(())
    }

    #[test]
    fn module_import_keeps_macro_struct_literal_field_names() -> anyhow::Result<()> {
        assert_field_import_preserved("inspect!({ State { device: device() } });")
    }

    #[test]
    fn module_import_keeps_macro_struct_pattern_field_names() -> anyhow::Result<()> {
        assert_field_import_preserved("inspect!({ let State { device: local } = input; local });")
    }

    #[test]
    fn module_import_keeps_macro_shorthand_and_its_local_binding() -> anyhow::Result<()> {
        assert_field_import_preserved(
            "inspect!({ let State { device } = input; State { device } });",
        )
    }

    #[test]
    fn module_import_keeps_function_value_field_shorthand() -> anyhow::Result<()> {
        assert_field_import_preserved(
            "struct Callback { device: fn() -> u8 } let callback = Callback { device };",
        )
    }

    #[test]
    fn module_import_keeps_spawn_binding_used_by_path_mounted_child() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let source_root = dir.path().join("src");
        std::fs::create_dir(&source_root)?;
        let tests = dir.path().join("tests");
        std::fs::create_dir(&tests)?;
        std::fs::write(
            source_root.join("lib.rs"),
            "mod screen_population_tests { pub fn spawn() {} } mod screen_assembly;",
        )?;
        let path = source_root.join("screen_assembly.rs");
        let text = "use crate::screen_population_tests::spawn;\n\
                    fn check() { spawn(); }\n\
                    #[path = \"../tests/patch_stubs.rs\"] mod patch_stubs;\n";
        std::fs::write(&path, text)?;
        std::fs::write(
            tests.join("patch_stubs.rs"),
            "use super::spawn; fn check() { spawn(); }",
        )?;
        let sources = ParsedSources::default();
        let module_map = sources.module_map(&source_root);
        let (_, fixes) = super::scan_file(
            dir.path(),
            super::CrateSources {
                source_root: &source_root,
                sources:     &sources,
            },
            &path,
            &module_map,
            &BTreeSet::new(),
        )?;
        crate::fixes::imports::apply_fixes(&fixes.try_into()?)?;
        let rewritten = std::fs::read_to_string(path)?;
        syn::parse_file(&rewritten)?;
        assert_eq!(
            rewritten, text,
            "the child still imports the parent binding"
        );
        Ok(())
    }

    /// `tests/ticket.rs` mounts `src/ticket/child.rs` a second time, but no build compiles
    /// that mount. The child still imports the parent binding, so the parent import stays.
    /// `src/ticket/old.rs` has only a switched-off declaration, so the scan reports nothing in it.
    #[test]
    fn switched_off_modules_do_not_change_the_scan() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = std::fs::canonicalize(dir.path())?;
        std::fs::create_dir_all(root.join("src/ticket"))?;
        std::fs::create_dir(root.join("tests"))?;
        for (file, text) in [
            ("src/lib.rs", "mod facts;\nmod ticket;\n"),
            ("src/facts.rs", "pub(crate) fn line_count() {}\n"),
            (
                "src/ticket/mod.rs",
                "mod child;\n#[cfg(false)]\nmod old;\nuse crate::facts::line_count;\n\
                 fn count() { line_count(); }\n",
            ),
            (
                "src/ticket/child.rs",
                "use super::line_count;\nfn count() { line_count(); }\n",
            ),
            (
                "src/ticket/old.rs",
                "use crate::facts::line_count;\nfn count() { line_count(); }\n",
            ),
            (
                "tests/ticket.rs",
                "#[cfg(false)]\n#[path = \"../src/ticket/child.rs\"]\nmod child;\n",
            ),
        ] {
            std::fs::write(root.join(file), text)?;
        }
        let selection =
            fixture_analysis::fixture_selection(&root, &["src/lib.rs", "tests/ticket.rs"]);
        let sources = ParsedSources::for_selection(&selection);
        let scan = super::scan_selection(&selection, &sources)?;
        let reported = scan
            .findings
            .iter()
            .map(|finding| finding.path.as_str())
            .collect::<Vec<_>>();
        assert!(reported.is_empty(), "{reported:?}");
        Ok(())
    }

    #[test]
    fn module_import_keeps_imported_macro_binding() -> anyhow::Result<()> {
        let text = "mod helpers {\n\
                    macro_rules! check_property { ($e:expr) => { $e }; }\n\
                    pub(crate) use check_property;\n\
                    }\n\
                    use crate::helpers::check_property;\n\
                    fn check() { check_property!(true); }\n";
        assert_eq!(rewrite_fixture(text)?, text);
        Ok(())
    }

    #[test]
    fn module_import_fix_keeps_if_let_registration_row_local() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(
            dir.path().join("lib.rs"),
            "mod invocation_rows; mod consumer;",
        )?;
        std::fs::write(
            dir.path().join("invocation_rows.rs"),
            "pub struct Row { pub invocation_id: u64 } pub fn row() {}",
        )?;
        let path = dir.path().join("consumer.rs");
        let text = r"use super::invocation_rows::row;
fn registration_row() -> Result<super::invocation_rows::Row, ()> {
    Ok(super::invocation_rows::Row { invocation_id: 0 })
}
fn collect(identity: u64) {
    row();
    let mut rows = Vec::new();
    if let Ok(mut row) = registration_row() {
        row.invocation_id = identity;
        rows.push(row);
    } else {
        row();
    }
    row();
}
";
        std::fs::write(&path, text)?;
        let sources = ParsedSources::default();
        let module_map = sources.module_map(dir.path());
        let (findings, fixes) = super::scan_file(
            dir.path(),
            super::CrateSources {
                source_root: dir.path(),
                sources:     &sources,
            },
            &path,
            &module_map,
            &BTreeSet::new(),
        )?;
        assert_eq!(findings.len(), 1);
        crate::fixes::imports::apply_fixes(&fixes.try_into()?)?;
        let rewritten = std::fs::read_to_string(&path)?;
        assert_eq!(
            rewritten,
            text.replace(
                "use super::invocation_rows::row;",
                "use super::invocation_rows;"
            )
            .replace("row();", "invocation_rows::row();")
        );
        Ok(())
    }

    #[test]
    fn full_file_scan_shares_one_index_across_both_detectors() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("lib.rs");
        let calls = "crate::util::run();".repeat(128);
        for gate in ["", "#[cfg(any(unix, windows))]\n"] {
            let text = format!(
                "mod util {{ pub fn run() {{}} }} {gate}use crate::util::run; \
                 {gate}fn f() {{ run(); {calls} }} \
                 mod nested {{ {gate}use crate::util::run; {gate}fn g() {{ run(); }} }}"
            );
            std::fs::write(&path, &text)?;
            let sources = ParsedSources::default();
            let module_map = sources.module_map(dir.path());
            let crate_sources = super::CrateSources {
                source_root: dir.path(),
                sources:     &sources,
            };
            let parsed = sources.source(&path)?;
            let before = ImportSource::construction_count();
            let source = ImportSource::new(parsed.text());
            let (imports, calls) =
                super::detect_candidates(crate_sources, &source, &[], parsed.syntax()?);
            assert_eq!(ImportSource::construction_count() - before, 1);
            assert_eq!(imports.len(), 2);
            assert_eq!(calls.len(), 128);
            assert!(
                imports
                    .iter()
                    .all(|site| site.conditional_attributes.render("") == gate)
            );
            assert!(
                calls
                    .iter()
                    .all(|site| site.conditional_attributes.render("") == gate)
            );
            let before = ImportSource::construction_count();
            let (findings, fixes) = super::scan_file(
                dir.path(),
                crate_sources,
                &path,
                &module_map,
                &BTreeSet::new(),
            )?;
            assert_eq!(ImportSource::construction_count() - before, 1);
            assert!(!findings.is_empty());
            assert!(!fixes.is_empty());
        }
        Ok(())
    }

    #[test]
    fn file_scan_keeps_module_import_through_ancestor_reexport() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir_all(dir.path().join("a/b"))?;
        let path = dir.path().join("lib.rs");
        let text = concat!(
            "pub mod a;\nuse crate::a::b::c::ancestor::api;\n",
            "fn f() { api::run(); }\n",
        );
        for (file, contents) in [
            ("lib.rs", text),
            ("a.rs", "pub mod b; pub mod api { pub fn run() {} }"),
            ("a/b.rs", "pub mod c;"),
            ("a/b/c.rs", "pub use super::super as ancestor;"),
        ] {
            std::fs::write(dir.path().join(file), contents)?;
        }
        let sources = ParsedSources::default();
        let module_map = sources.module_map(dir.path());
        let (findings, fixes) = super::scan_file(
            dir.path(),
            super::CrateSources {
                source_root: dir.path(),
                sources:     &sources,
            },
            &path,
            &module_map,
            &BTreeSet::new(),
        )?;
        assert!(findings.is_empty());
        assert!(fixes.is_empty());
        assert_eq!(std::fs::read_to_string(path)?, text);
        Ok(())
    }

    #[test]
    fn import_plans_preserve_scope_and_only_reserve_replacements() -> anyhow::Result<()> {
        let source = "mod tests {}";
        let syntax = syn::parse_file(source)?;
        let indexed = ImportSource::new(source);
        let mut rewritten = ModuleImports::from_syntax(&syntax, &indexed, &[])?;
        let gates = super::ConditionalAttributes::default();
        let parent = FunctionImportPolicy::Parent;
        let other = FunctionImportPolicy::Module { name: "tool" };
        assert!(matches!(
            parent.import_plan(&mut rewritten, 0, "crate::tool", &gates),
            ImportRewritePlan::DeleteRedundant
        ));
        assert!(!rewritten.has_reservations());
        let kept_source = "use crate::tool;";
        let kept_syntax = syn::parse_file(kept_source)?;
        let kept_index = ImportSource::new(kept_source);
        let mut existing = ModuleImports::from_syntax(&kept_syntax, &kept_index, &[])?;
        assert!(matches!(
            other.import_plan(&mut existing, 0, "crate::tool", &gates),
            ImportRewritePlan::DeleteRedundant
        ));
        assert!(!existing.has_reservations());
        let nested_source = "mod tests { use crate::tool; }";
        let nested_syntax = syn::parse_file(nested_source)?;
        let nested_index = ImportSource::new(nested_source);
        let mut rewritten = ModuleImports::from_syntax(&nested_syntax, &nested_index, &[])?;
        assert!(matches!(
            other.import_plan(&mut rewritten, 0, "crate::tool", &gates),
            ImportRewritePlan::ReplaceWithModule
        ));
        // Start with an empty nested scope while retaining a root reservation,
        // just as the original plan test changed its retained-import input.
        let mut rewritten = ModuleImports::from_syntax(&syntax, &indexed, &[])?;
        assert!(matches!(
            other.import_plan(&mut rewritten, 0, "crate::tool", &gates),
            ImportRewritePlan::ReplaceWithModule
        ));
        assert!(matches!(
            other.import_plan(&mut rewritten, 0, "crate::tool", &gates),
            ImportRewritePlan::DeleteDuplicate
        ));
        let nested = rewritten.offset_for_scope(&["tests".to_string()]);
        // A separate empty nested scope still needs its own import.
        assert!(matches!(
            other.import_plan(&mut rewritten, nested, "crate::tool", &gates),
            ImportRewritePlan::ReplaceWithModule
        ));
        assert_eq!(parent.reference("run", 2), "super::super::super::run");
        assert_eq!(other.reference("run", 2), "tool::run");
        Ok(())
    }
    #[test]
    fn rewrite_bindings_keep_checked_lines_references_and_groups_together() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("lib.rs"), "mod util { pub fn run() {} }")?;
        let sources = ParsedSources::default();
        let text = "// é\nuse crate::util::run;\nfn f() { run(); }\n";
        let source = ImportSource::new(text);
        let syntax = syn::parse_file(text)?;
        let crate_sources = super::CrateSources {
            source_root: dir.path(),
            sources:     &sources,
        };
        let (candidates, _) = super::detect_candidates(crate_sources, &source, &[], &syntax);
        let mut grouped = super::group_candidates_by_module(candidates);
        let names = super::ImportedNames {
            functions:       BTreeSet::from(["run".to_string()]),
            written_modules: BTreeMap::new(),
            inline_calls:    BTreeMap::new(),
        };
        let mut collector = super::ReferenceCollector::new(&source, crate_sources, &[], &names);
        syn::visit::Visit::visit_file(&mut collector, &syntax);
        let references = collector.references?;
        let bindings = super::RewriteBinding::collect(&source, &grouped, &references)?;
        assert_eq!(bindings.len(), 1);
        let binding = &bindings[0];
        assert_eq!(
            binding.location.span.start().source_line(),
            "use crate::util::run;"
        );
        assert_eq!(binding.references.len(), 1);
        assert_eq!(binding.group.bare_name, "util");
        assert_eq!(binding.group.full_path, "util");
        let context = super::ScanFileContext::new(dir.path(), dir.path(), text);
        let fixes = super::build_reference_fixes(&context, binding);
        assert_eq!(fixes.len(), 1);
        assert_eq!(fixes[0].replacement, "util::run");
        assert_eq!(
            fixes[0].import_group.as_ref().map(|group| &group.full_path),
            Some(&binding.group.full_path)
        );
        let unbound = [super::ImportReference {
            import_start:   LineColumn {
                line:   3,
                column: 0,
            },
            bare_reference: super::BareReference {
                name:             "run".to_string(),
                byte_start:       0,
                byte_end:         0,
                inline_mod_depth: 0,
            },
        }];
        let bindings = super::RewriteBinding::collect(&source, &grouped, &unbound)?;
        assert_eq!(bindings.len(), 1);
        assert!(bindings[0].references.is_empty());
        for position in [
            LineColumn {
                line:   0,
                column: 0,
            },
            LineColumn {
                line:   8,
                column: 0,
            },
            LineColumn {
                line:   2,
                column: 100,
            },
        ] {
            grouped.get_mut("crate::util").context("missing module")?[0].span_start = position;
            assert!(super::RewriteBinding::collect(&source, &grouped, &references).is_err());
        }
        Ok(())
    }

    #[test]
    fn file_scan_preserves_diagnostic_lines_and_exact_rewrite_bytes() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("lib.rs");
        let text = concat!(
            "// é\nmod util { pub fn run() {} }\n",
            "use crate::util::run;\n",
            "fn f() { let α = (); run(); crate::util::run(); }\n",
        );
        std::fs::write(&path, text)?;
        let sources = ParsedSources::default();
        let module_map = sources.module_map(dir.path());
        let before = ImportSource::construction_count();
        let (findings, mut fixes) = super::scan_file(
            dir.path(),
            super::CrateSources {
                source_root: dir.path(),
                sources:     &sources,
            },
            &path,
            &module_map,
            &BTreeSet::new(),
        )?;
        assert_eq!(ImportSource::construction_count() - before, 1);
        assert_eq!(findings.len(), 2);
        assert_eq!(findings[0].source_line, "use crate::util::run;");
        assert_eq!(
            findings[1].source_line,
            "fn f() { let α = (); run(); crate::util::run(); }"
        );
        assert_eq!(findings[1].highlight_len, "crate::util::run".len());
        #[cfg(unix)]
        {
            let linked_root = dir.path().join("linked");
            std::os::unix::fs::symlink(dir.path(), &linked_root)?;
            let physical = std::fs::canonicalize(&path)?;
            let (linked_findings, _) = super::scan_file(
                &linked_root,
                super::CrateSources {
                    source_root: dir.path(),
                    sources:     &sources,
                },
                &physical,
                &module_map,
                &BTreeSet::new(),
            )?;
            assert_eq!(linked_findings.len(), 2);
            for finding in linked_findings {
                assert_eq!(
                    finding.path, "lib.rs",
                    "linked analysis roots keep relative paths"
                );
            }
        }
        fixes.sort_by_key(|fix| Reverse(fix.start));
        let mut rewritten = text.to_string();
        for fix in fixes {
            rewritten.replace_range(fix.start..fix.end, &fix.replacement);
        }
        assert_eq!(
            rewritten,
            concat!(
                "// é\nmod util { pub fn run() {} }\n",
                "use crate::util;\n",
                "fn f() { let α = (); util::run(); util::run(); }\n",
            )
        );
        Ok(())
    }
}
