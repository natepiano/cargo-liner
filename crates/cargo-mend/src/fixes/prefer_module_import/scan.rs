use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::ops::Range;
use std::path::Path;

use anyhow::Context;
use anyhow::Result;
use syn::File;
use syn::Item;
use syn::spanned::Spanned;
use syn::visit::Visit;

use super::descendant_imports;
use super::function_imports::ImportDetector;
use super::function_imports::ImportTarget;
use super::function_imports::RawCandidate;
use super::inline_calls;
use super::inline_calls::InlineCallCandidate;
use super::inline_calls::InlineCallDetector;
use super::references::BareReference;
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

    fn reference(self, name: &str, inline_mod_depth: usize) -> String {
        match self {
            Self::Parent => format!("{}{name}", "super::".repeat(inline_mod_depth + 1)),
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
        references: &'a [BareReference],
    ) -> Result<Vec<Self>> {
        let mut bindings = Vec::new();
        let mut by_name = BTreeMap::new();
        for function in candidates.values().flatten() {
            by_name.insert(function.function_name.as_str(), bindings.len());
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
            let index = by_name
                .get(reference.name.as_str())
                .context("reference has no function import candidate")?;
            bindings[*index].references.push(reference);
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
        for path in ModuleImports::source_files(sources, package_root) {
            let (findings, fixes) = scan_file(
                selection.analysis_root.as_path(),
                CrateSources {
                    source_root: &source_root,
                    sources,
                },
                &path,
                &module_map,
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
        .with_included_text(crate_sources.sources.included_text(path));

    let mut module_to_functions = fixable_function_candidates(
        &FileScope {
            file_context: &file_context,
            syntax,
            module_map,
            sources: crate_sources.sources,
            current_module_path: &current_module_path,
            imports: &imports,
        },
        raw_candidates,
        &mut inline_candidates,
    )?;

    if module_to_functions.is_empty() && inline_candidates.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }

    let imported_names: BTreeSet<String> = module_to_functions
        .values()
        .flatten()
        .map(|candidate| candidate.function_name.clone())
        .collect();

    let mut collector = ReferenceCollector::new(indexed, &imported_names);
    Visit::visit_file(&mut collector, syntax);

    drop_preserved_import_candidates(&collector.preserved_imports, &mut module_to_functions);
    let references = collector
        .references?
        .into_iter()
        .filter(|reference| !collector.preserved_imports.contains(&reference.name))
        .collect::<Vec<_>>();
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

/// What the candidate drops read about the scanned file.
struct FileScope<'a> {
    file_context:        &'a ScanFileContext<'a>,
    syntax:              &'a File,
    module_map:          &'a ModuleMap,
    sources:             &'a ParsedSources,
    current_module_path: &'a [String],
    imports:             &'a ModuleImports,
}

/// The function import candidates grouped by module, without those whose
/// rewrite would not compile; drops the colliding inline call candidates too.
fn fixable_function_candidates(
    scope: &FileScope<'_>,
    candidates: Vec<RawCandidate>,
    inline_candidates: &mut Vec<InlineCallCandidate>,
) -> Result<BTreeMap<String, Vec<RawCandidate>>> {
    let mut module_to_functions = group_candidates_by_module(candidates);
    let detected_counts = function_name_counts(&module_to_functions);

    drop_names_of_included_text(scope.imports, &mut module_to_functions);

    drop_colliding_candidates(
        scope.file_context,
        scope.imports,
        &mut module_to_functions,
        inline_candidates,
    )?;

    descendant_imports::drop_candidates_reached_by_descendants(
        scope.syntax,
        scope.module_map,
        scope.sources,
        scope.current_module_path,
        &mut module_to_functions,
    );

    // `drop_candidates_colliding_with_each_other` runs after the other filters so they can remove
    // one side and eliminate a collision.
    drop_candidates_colliding_with_each_other(&mut module_to_functions, inline_candidates);

    drop_partly_dropped_names(&detected_counts, &mut module_to_functions);

    Ok(module_to_functions)
}

/// How many candidates of the file import each function name, in all scopes.
fn function_name_counts(
    module_to_functions: &BTreeMap<String, Vec<RawCandidate>>,
) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for candidate in module_to_functions.values().flatten() {
        *counts.entry(candidate.function_name.clone()).or_default() += 1;
    }
    counts
}

/// Drop each function name that lost a candidate since `detected_counts`.
/// `RewriteBinding::collect` finds references by function name for the whole file. A candidate
/// that stays in one scope would also rewrite the calls in the scope that lost its candidate,
/// and that scope gets no module import (E0433).
fn drop_partly_dropped_names(
    detected_counts: &BTreeMap<String, usize>,
    module_to_functions: &mut BTreeMap<String, Vec<RawCandidate>>,
) {
    let partly_dropped_names = function_name_counts(module_to_functions)
        .into_iter()
        .filter(|(name, count)| detected_counts.get(name) != Some(count))
        .map(|(name, _)| name)
        .collect();
    drop_preserved_import_candidates(&partly_dropped_names, module_to_functions);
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
/// unresolved (E0425).
fn drop_preserved_import_candidates(
    preserved_names: &BTreeSet<String>,
    module_to_functions: &mut BTreeMap<String, Vec<RawCandidate>>,
) {
    module_to_functions.retain(|_, functions| {
        functions.retain(|candidate| !preserved_names.contains(&candidate.function_name));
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
                    .reference(&reference.name, reference.inline_mod_depth),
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
    use std::collections::BTreeSet;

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

    /// The top-level import collides with `second::tools`. When only the import in `inner`
    /// changed, the call in `check` became `tools::run()` and named `second::tools`.
    #[test]
    fn module_import_keeps_a_function_name_that_collides_in_one_scope() -> anyhow::Result<()> {
        let text = "mod first { pub mod tools { pub fn run() {} } }\n\
                    mod second { pub mod tools {} }\n\
                    use crate::first::tools::run;\n\
                    use crate::second::tools;\n\
                    fn check() { run(); }\n\
                    mod inner { use crate::first::tools::run; fn check() { run(); } }\n";
        assert_eq!(rewrite_fixture(text)?, text);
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
            let (findings, fixes) =
                super::scan_file(dir.path(), crate_sources, &path, &module_map)?;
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
        let (candidates, _) = super::detect_candidates(
            super::CrateSources {
                source_root: dir.path(),
                sources:     &sources,
            },
            &source,
            &[],
            &syntax,
        );
        let mut grouped = super::group_candidates_by_module(candidates);
        let names = BTreeSet::from(["run".to_string()]);
        let mut collector = super::ReferenceCollector::new(&source, &names);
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
        let unbound = [super::BareReference {
            name:             "unbound".to_string(),
            byte_start:       0,
            byte_end:         0,
            inline_mod_depth: 0,
        }];
        assert!(super::RewriteBinding::collect(&source, &grouped, &unbound).is_err());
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
