# Safe import and visibility fixes

cargo-mend plans import and visibility edits against syntax, module identity, and compiler evidence.
An automatic edit must remain valid for every observed mount of a shared source file.

Paths below are relative to `crates/cargo-mend/src/`.

## Module identity and shared sources

`rust_syntax/module_map.rs` follows module declarations, resolved `include!` paths, and `#[path]` mounts.
It recognizes raw identifier spellings and declarations inside supported nested syntax.
`ModuleMap` derives module ancestry from these mounts rather than the physical folder hierarchy.
Plain `mod` declarations and top-level `#[path]` attributes can resolve relative to different directories.
The existing sibling module file takes precedence where the syntax permits it.

`rust_syntax/attribute_build_gate.rs` finds a constant false `cfg` on a module declaration, such as `#[cfg(false)]`.
No build compiles that module, so its declaration adds no mount.
The import scans skip a file when all of its declarations are switched off.
A platform, feature, or test gate still adds a mount, because another build can compile the module.
The code of an inline switched-off module stays in the scan of its file.
A `cfg_attr` whose predicate is true in every build applies its `#[path]` directly.
Every other `cfg_attr` path keeps the default file and the named file as candidates.
`compiler/cfg_excluded_references.rs` still reads a switched-off file, so an item that the file names keeps its visibility.

`ParsedSources::is_included` in `rust_syntax/parsed_sources.rs` names the files that an `include!` with a resolved path mounts.
All selected packages share this record, and it covers nested includes.
The four import scans skip such a file, because its text shares the scope of each file that includes it.
`SourceReachEdge` in `rust_syntax/included_text.rs` resolves a literal path and `concat!(env!("CARGO_MANIFEST_DIR"), "/path")`.
`ParsedSources` records the manifest directory of each package whose targets compile the including file.
`ParsedSources::with_proposed_text` keeps these directories for the later passes of a re-export chain.
A file that several packages compile gives one path for each package.
Each other computed path, such as one with `OUT_DIR`, stays unresolved, so mend does not know the included file.

`ParsedSources::included_text` gives the text that `include!` adds to each inline module of a file, nested includes too.
A new import must not bind a name that this text has as a word, and a fix must not remove or rename the import of such a name.
`IncludedText::can_have_name` makes this check for the scans and for `plan_module_imports`.
`ParsedSource` keeps one word set for each file, so all checks of one run split the text once.
The check does not separate namespaces, and it counts a word in a comment or a literal.
It uses the module scope also for an import in a function body.
If the path is unresolved or the text cannot be read, each name in that inline module counts as a word of the text.

`FileModulePath::{Known, SeveralParents}` records whether one relative module path is unambiguous.
A file with several parents cannot safely receive a rewrite that assumes one meaning for `super`.
Unknown package reach, including each nonliteral include, prevents an unsafe shared-source edit.
Renamed custom macros and attribute or derive expansion lie outside this syntax-only mount guarantee.

`compiler/persistence/visibility_constraint.rs` defines `SourceModuleMount` and visibility agreement.
A mount combines a package root with a module path.
Library, binary, and test compilations of the same module are evidence for one mount.
An automatic annotation change requires agreement across all relevant mounts.
Missing, unknown, silent, or conflicting proposals keep the current visibility.
Child declarations changed by a parent facade edit receive the same agreement checks.
`PubUseNarrowingSite` in `compiler/persistence/schema.rs` identifies these affected sites.
Manual diagnostics remain available once per finding.
`FINDINGS_SCHEMA_VERSION` in `compiler/constants.rs` rejects incompatible stored report shapes.

`fixes/subtree_reexport/scan.rs` applies the same cross-package agreement to re-export edits.
Source membership distinguishes nested packages; a directory-prefix test does not.
The planner preserves module declarations even when their rewritten file becomes empty.

## One import owner

`fixes/imports/module_imports.rs` defines `ModuleImports`.
Prefer-module-import, imports-at-top, inline path, and facade edits use that shared owner.
It identifies a binding by scope, resolved target, and name.
Equal syntactic paths to the same module therefore do not create duplicate imports.

Public and cfg-gated re-exports retain their coverage.
A private import covers only configurations the existing binding does not already cover.
`ImportCondition` represents those conditions.
It reads each gate through `CfgPredicate` in `rust_syntax/cfg_predicate.rs`, as every syntax scan of a `cfg` does.
A switched-off import, such as one behind `#[cfg(false)]`, supplies no configuration and stays in the source.
A destination glob that can provide the binding or trait prevents redundant import relocation.

`ModuleImports::move_import` also reads each block between the import and the scope that receives it.
`enclosing_blocks_conflict` keeps the import in place in these cases:

- The block has a glob.
- The block binds the imported name to a different target or to an item.
- The block binds the first name of the import path. The moved import and an import such as `use anyhow::anyhow` do not count. An alias such as `use tools::v2 as tools` counts.

An import whose `cfg` condition does not overlap the moved import does not count.
`move_import` also keeps an import of a `macro_rules!` macro of the same scope or of a block around the import. At the top of the module, that macro is not yet in scope (E0432).

`TargetModule::move_conflict` in `fixes/imports_at_top/name_uses.rs` looks for each use of the imported name before `imports_at_top` moves an import.
It follows name lookup from each use out to the module, and keeps the import in these cases:

- The use finds the import now, and finds a parameter, a variable or a generic parameter after the move.
- The use finds the import now, and a macro of a block between the import and the module can declare the name.
- The use finds nothing in the module now, such as the prelude name `Result`, and finds the import after the move.
- A block around the import has a macro that can declare the first name of the import path.

A child module counts when a glob leads from it to the module. `move_conflict` reads the files of child modules through the module map.
A value use counts only when `can_supply_value` cannot prove that the import supplies no value.
A use in the tokens of a macro counts as each kind of use.

The check has these limits:

- It reads a pattern name with a lowercase first letter as a new variable, not as a constant.
- It does not know the names that an item macro declares in a module.
- It does not look at method calls. A moved trait can add a second method of the same name (E0034).
- It does not see that a tuple struct with the name of its crate hides that crate.

These correct moves do not occur:

- The import is of a prelude item, such as `std::convert::TryFrom`, and other code uses the prelude name.
- A closure in the tokens of a macro has a parameter with the name of the import.
- A macro has the name of its crate, and its block and other code both use a path of that crate.
- A child module has a glob of an enum from a different crate or from a block.
- A child module has a glob, and mend cannot find the module of its path.

`plan_module_imports` declines an inserted import in an included file and permits the replacement of an existing one.
It also declines an edit that adds, removes or renames a name that the included text of the file has.
A declined import edit returns to the subtree re-export fact-exclusion loop.
The planner repeats without that finding and keeps the affected re-export.
`pub_use_fixes` has no such loop, so its scan skips a parent re-export whose name the included text can have.
The skip keeps the parent edit and the child visibility edit together.
Independent valid fixes remain eligible.
Filtering duplicate lines after rendering would miss these dependencies.

`LocalImportRelation::for_paths` requires a nonempty descendant suffix.
A self-module import is therefore not a descendant with an empty path.
This prevents an empty `use ;` edit.

A binding of a block can hide the first name of a child path, but not `crate`, `super` or `self`.
Three fixes therefore write no child path in a block when a binding can hide its first name:

- `analyze_use_tree` gives no shorter path for an import of a child in a `ScopeKind::Block`.
- `analyze_function_import` keeps the written module path when the shorter path starts with a child name.
- `CallerRewriter::import_path` in `fixes/facade_redirect/caller_rewrite.rs` writes `crate_path` when `BlockBindings::lookup_name` returns `MayBind` for the child name.
  `BlockBindings` comes from `fixes/inline_path_qualified_type/block_bindings.rs`.
  A glob can bind each name. A statement macro can also bind each name, except a macro of the standard library that `MacroBindings::binds_no_name` knows.

`CallerRewriter` also makes no change to a caller path whose first name a nearer block can bind.
`CallerRewriter::decline_unproven` then records the redirect in `FileRedirects::declined`.
`plan_file_callers` and `pub_use_fixes::scan_selection` keep each re-export that has a declined redirect.

An import in a function body that depends on a name of another such import moves to the file top one pass later.
A chain of three such imports can therefore need a second `mend --fix`.

## Protected uses and configuration gates

`fixes/prefer_module_import/scan.rs` preserves imports whose uses cannot accept a qualified replacement.
These include macro bindings, possible macro field names, field shorthand, and descendant-module access.
They also include each name in a macro of a pattern and in tokens that `syn` does not parse.
A function with no body has such tokens when it is outside a trait and an `extern` block.
`ReferenceCollector` in `references.rs` declares the names of each scope in `LexicalScopes` in `name_lookup.rs`.
`LexicalScopes::resolve` looks for the binding of each reference, from its block out to its module.
A binding that names only a module or a type does not hide a function import, so the lookup continues past it.
`ReferenceCollector` also visits function signatures, the types of `let` and closures, patterns, and the generic arguments of a path.
A function parameter does not hide an import in its own signature. A const parameter or a type parameter is in scope in its whole item.
An inline module inherits no import, but a glob such as `use super::*` leads to the enclosing module.
`RewriteBinding::collect` connects a reference to its import by the start of the `use` item.
A reference stays when it uses a local name or an import that the fix keeps.
All imports and references of a name stay in the file when one reference of an import can use a different binding:

- A nearer binding, or a second binding in the same scope, has a `cfg` gate.
- A block has a glob that the lookup does not follow. Only `use Choice::*` with an enum `Choice` of the same file does not count.
- A glob of a block, such as `use super::*`, leads to an enclosing module that has such a glob. In all other lookups, the glob of a module does not count. `descendant_imports.rs` checks the globs of a module that gets a new import.
- The crate sources do not show what a nearer import names.

One import stays with its calls when the rewrite would write `tools` and `tools` can be a different module, a type or an unknown import.
`LexicalScopes::reaches_module` makes this check, and `ReferenceCollector::kept_imports` holds the start of the `use` item.
Other imports of the same function name can still change with all their own calls, also the calls in types and signatures.
`reaches_module` looks outward from each call and from the import itself, through the blocks to the enclosing module.
It also reads the modules that a glob such as `use super::*` reaches.
An import with no call therefore also stays when its new name would hide a different module.
A call with a full path becomes `tools::run()` only when `reaches_module` proves the module at that call and the file scope can import the module.
`ReferenceCollector::importable_modules` holds these modules, and `ReferenceCollector::short_calls` holds these calls. The other calls keep their full path.

`use super::tools;` also binds a function or other value `tools` that the parent module has.
`ReferenceCollector::can_import_module` therefore refuses the import when both conditions are true:

- The scope already has a value `tools`, other than the import that the rewrite removes.
- `can_supply_value` in `item_search.rs` answers `true` for the parent module.

`can_supply_value` answers `false` only when it proves that the module supplies no such value.
It reads each item, import and glob in each `cfg` build. It answers `true` for an item macro and for the glob of an external crate.

`ModuleImports::collides` also refuses the import when `tools` is an external crate and the file uses that name outside the rewritten paths.
The external crates are `core`, `std`, the dependencies, and the library of the package.
`dependency_name` in `selection/metadata.rs` reads the `[lib] name` of a workspace dependency only. Another dependency has the name of its package.

A `let` in a match guard is in scope in the rest of the guard and in the body of the arm.

The same scopes identify shorthand bindings.
`descendant_imports.rs` records named imports, globs, qualified paths, and supported macro-token paths below the parent.
A child using `super::name` therefore keeps the parent binding it needs.
`Descendants::conflict_with_module` also refuses a module import that changes the meaning of its name in a child:

- The child has a glob of the parent and a second glob. The second glob supplies a different module or value of that name, so the name is ambiguous (E0659).
- A child file uses the name for an external crate, or for a module or a value from a glob of the parent. The new import hides that name.

`supplies_other_module` in `item_search.rs` finds these modules, also through a grouped or glob `pub use`.
An import of the same module that each build already has changes nothing, so it stops this check.

The macro-token walker treats ambiguous field uses conservatively.

`fixes/prefer_module_import/support.rs::function_definition` returns `FunctionDefinition::Defined` or `NotDefined`.
A function import becomes a module import only when the target module defines a `fn` of that name.
The definition can be in the module, in an inline `mod` block, or behind a `pub` re-export.
A trait, type or macro output with a snake_case name therefore keeps its import.
`reexport_target` reads a bare first segment, as in `pub(crate) use source::run;`, as a child module of the holding module.
The module check and the function check share it.
A glob or grouped `pub use` is not followed, so an import through one is kept.

`ModuleResolver` in `fixes/prefer_module_import/support.rs` resolves names in the
module namespace. A re-export of a module resolves to that module. A re-export
of a function or type resolves to `ModuleResolution::NotModule`. Names compare
without the raw identifier prefix, so `r#outer` and `outer` match.

Each `ModuleBinding { parent, name }` has a set of declared module candidates.
A `ModuleResolutionPass` computes each binding once. A cycle reads the known
candidates. A pass repeats only when a binding read during a cycle gains
candidates. The finite set of declared modules bounds this growth. The result
is independent of lookup order.

For example, mend can rewrite `use super::reachability::reachability;` as
`use super::reachability;` and qualify the call as
`reachability::reachability(...)`. The type import remains separate.

`fixes/imports/gate_tracking.rs` supplies `gate_tracking_visit!`.
It collects enclosing cfg attributes from items, parameters, fields, generics, patterns, and attribute-bearing expressions.
Both imports-at-top and inline-path fixes use it.
Adding a cfg-bearing syntax node requires coverage in this tracker.
Otherwise moving its import can change which platforms compile it.

`fixes/inline_path_qualified_type/visitor.rs` includes a leading `::` in an absolute path's replacement span.
The replacement ends at the last identifier and leaves generic arguments intact.
`process.rs` preserves external-crate identity when resolving the inserted import.
A local alias must not capture the absolute external name.
Diagnostic highlighting uses the replacement's byte span.

## Written and macro-made visibility

`compiler/visibility/source.rs::visibility_origin` decides whether a person wrote a declaration's visibility.
Items, impl items, foreign items and fields call it.
A `VisibilityOrigin::MacroMade` result skips every visibility finding and fix.
The rules apply in order:

1. A span from an expansion is macro-made.
2. A definition outside any expansion (`tcx.expn_that_defined` is root) is written.
3. A derive output is macro-made.
4. Any other macro output is macro-made when its visibility ends after its name starts.

A proc macro can make an item with `quote_spanned!` on written spans and copy the struct's `pub`.
No span then has an expansion context, so `from_expansion` cannot see it.
Rule 4 reads the span order from rustc and reads no source file.

`compiler/visibility/use_sites.rs::UseSiteCollector` records each use of an item, so mend keeps a `pub(crate)` that another module needs.
`visit_pat` records the path of a `PatKind::Struct` pattern through `record_qpath`, as tuple-struct and path patterns do.
`let child::Point { x, y } = …;` in a crate root thus counts as a use of `child::Point`.
`record_target` maps a variant to its enum, so a qualified struct-variant pattern counts as a use of the enum.
A pattern regression test needs an unused control item that mend still reports.
It also needs a project `mend.toml` that pins `[generated] markers = []` and the diagnostic.
Without them, the test also passes when the file is skipped or the diagnostic is off.

## Generated sources

mend neither reports nor fixes a generated source file, such as spacetime bindings.

The `[generated]` table holds `markers` and `header_lines`, in the global config and in a project `mend.toml`.
A project key overrides the global key.
The defaults are `["@generated", "AUTOMATICALLY GENERATED"]` and 5.
`config/generated_sources.rs` holds the type, and `ProjectGeneratedSources::resolve(global)` applies the override.

`rust_syntax/generated_sources.rs::SourceOwnershipClassifier` returns `SourceOwnership::{Generated, Authored}`.
A file is generated when a marker is in its first `header_lines` lines.
A file is also generated when its parent module file (`D/mod.rs` or `D.rs`) is generated.
Cargo target roots have no parent, and ancestry follows the mounted module path.
The per-pass cache uses the physical file identity, so re-entry cannot recurse.

The filters apply in this order:

1. `MendRunner::scan_checked_sources` drops each finding in a generated file, after the syntax-scan findings merge.
2. `MendRunner::retain_authored_facts` removes pub-use fix facts with a generated child or parent.
3. `SyntaxScans::retain_authored` and `ValidatedFixSet::retain_authored` drop import, prefer-module-import, inline-path and imports-at-top fixes in generated files.
4. A pub-use facade or subtree re-export proposal with any edit in a generated file is rejected whole, in the first pass and in each chain pass. Its finding stays in the report.

A per-file report filter does not protect callers, because facade and subtree fixes edit caller and ancestor files.
Each proposal therefore checks every edit path.
The compiler facts cache is stored before the filter, so the generated settings are not part of the compiler fingerprint.

## Function-length protection

`fixes/runner/function_length/` measures functions changed by a proposed fix.
It formats proposed text with workspace rustfmt settings when the measurement requires it.
Body counting excludes blank lines and comment lines as clippy does.
The threshold comes from `clippy.toml`, or the clippy default.
Formatter detection is cached, and short functions avoid unnecessary formatter processes.

A function that crosses the threshold retains its original names and function-scope imports.
Other functions can retain their independent rewrites.
A function already over the limit keeps its existing eligibility.
An explicit allow or expect for the lint also keeps that eligibility.
The notice names the function and measured count without making the run fail.
A second run remains stable.
The tool does not split a function automatically.
A relocation pass that depends on a protected function stays out as one unit.

## Invariants and rationale

1. Resolve module identity from source mounts.
2. Require shared-source agreement before automatic visibility edits.
3. Route import changes through `ModuleImports`.
4. Preserve enclosing cfg conditions and unqualified-only uses.
5. Preserve absolute-path identity and generic arguments.
6. Reject an import-dependent plan as a whole when its binding cannot be written safely.
7. Keep valid independent fixes when another edit is declined.
8. Change only a visibility that a person wrote.
9. Never report or edit a generated source file.

These constraints prioritize compilable edits over the number of automatic rewrites.
See [compiler validation](compiler-validation.md) for build checks, rollback, and wrapper lifetime.
