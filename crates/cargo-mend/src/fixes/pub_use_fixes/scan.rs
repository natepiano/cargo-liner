use std::collections::BTreeMap;
use std::path::Path;
use std::path::PathBuf;

use anyhow::Context;
use anyhow::Result;

use super::parent_boundary;
use super::parent_boundary::ParentBoundaryKey;
use super::validated_plan;
use super::validated_plan::ParentModuleFile;
use super::validated_plan::ValidatedPubUsePlan;
use crate::config::DiagnosticCode;
use crate::fixes::facade_redirect;
use crate::fixes::facade_redirect::SourceLines;
use crate::fixes::imports::OwnedFix;
use crate::fixes::imports::UseFix;
use crate::fixes::imports::ValidatedFixSet;
use crate::reporting::FixSite;
use crate::reporting::FixSupport;
use crate::reporting::Report;
use crate::rust_syntax::FileModulePath;
use crate::rust_syntax::ParsedSources;
use crate::rust_syntax::SourceOwnershipClassifier;
use crate::selection::Selection;

pub(crate) struct PubUseFixScan {
    pub fixes:   ValidatedFixSet,
    pub applied: usize,
    pub skipped: usize,
}

struct PubUseFixFact {
    child_file:      PathBuf,
    child_line:      usize,
    child_item_name: String,
    parent_module:   PathBuf,
    parent_line:     usize,
    child_module:    String,
    finding:         FixSite,
}

struct PubUseCandidate {
    child_file:         PathBuf,
    child_line:         usize,
    child_module:       String,
    exported_name:      String,
    parent_module_path: Vec<String>,
    target_item_path:   Vec<String>,
}

#[derive(Default)]
struct ParentExports {
    exports: Vec<(String, String)>,
    finding: Option<FixSite>,
}

struct PubUseAnalysis {
    supported_plans: Vec<ValidatedPubUsePlan>,
    skipped:         usize,
}

enum CandidateScreening {
    Accept(NarrowablePubUseCandidate),
    Skip,
}

enum CandidateExportMatch {
    Matches,
    Mismatch,
}

/// Byte range of a bare `pub` keyword inside a child source file — exactly the
/// text `--fix-pub-use` replaces with `pub(super)`.
struct BarePubKeyword {
    start: usize,
    end:   usize,
}

enum ChildVisibilityState {
    /// The declaration is annotated bare `pub`, so narrowing it to
    /// `pub(super)` is a single keyword rewrite.
    PlainPub(BarePubKeyword),
    /// The declaration is already reachable from less than bare `pub` — either
    /// a restricted annotation (`pub(crate)`, `pub(super)`, `pub(in …)`) or no
    /// `pub` at all. The pub-use fixer never rewrites those.
    NarrowerThanPub,
}

/// A candidate whose child declaration was confirmed rewritable, carrying the
/// keyword range the narrowing edit will replace.
struct NarrowablePubUseCandidate {
    candidate:        PubUseCandidate,
    bare_pub_keyword: BarePubKeyword,
}

pub(crate) fn scan_selection(
    selection: &Selection,
    report: &Report,
    parsed_sources: &ParsedSources,
    source_ownership: &SourceOwnershipClassifier,
) -> Result<PubUseFixScan> {
    let mut fixes = Vec::new();
    let facts = collect_pub_use_fix_facts(selection, report);
    let PubUseAnalysis {
        mut supported_plans,
        mut skipped,
    } = analyze_pub_use_candidates(&facts, parsed_sources)?;
    let mut callers = loop {
        let callers =
            validated_plan::rewrite_subtree_imports_for_plans(&supported_plans, parsed_sources)?;
        let mut rejected = OwnedFix::generated_owners(&callers.fixes, source_ownership)?;
        rejected.extend(callers.declined);
        if rejected.is_empty() {
            break callers
                .fixes
                .into_iter()
                .map(|mut owned| {
                    owned.fix.finding = owned
                        .facts
                        .first()
                        .and_then(|&index| supported_plans[index].child_narrowing.finding.clone());
                    owned.fix
                })
                .collect::<Vec<_>>();
        }
        skipped += rejected.len();
        supported_plans = supported_plans
            .into_iter()
            .enumerate()
            .filter_map(|(index, plan)| (!rejected.contains(&index)).then_some(plan))
            .collect();
    };
    facade_redirect::dedup_fixes(&mut callers);
    for plan in &supported_plans {
        fixes.push(plan.child_narrowing.clone());
    }

    for (parent_boundary, exports) in group_parent_pub_use_plans(&supported_plans) {
        let mut use_fix = parent_boundary::build_parent_pub_use_edit_for_exports(
            &parent_boundary,
            &exports.exports,
            parsed_sources,
        )?;
        use_fix.finding = exports.finding;
        fixes.push(use_fix);
    }
    fixes.extend(callers);
    let fixes = ValidatedFixSet::try_from((fixes, parsed_sources))?;

    Ok(PubUseFixScan {
        fixes,
        applied: supported_plans.len(),
        skipped,
    })
}

fn collect_pub_use_fix_facts(selection: &Selection, report: &Report) -> Vec<PubUseFixFact> {
    let root = &selection.analysis_root;
    let findings = report
        .findings
        .iter()
        .filter(|finding| finding.fix_support() == FixSupport::PubUse)
        .filter_map(|finding| {
            let item = finding.item.as_deref()?;
            let name = item.rsplit_once(' ').map_or(item, |(_, name)| name);
            Some((
                (finding.path.as_str(), finding.line, name),
                finding.diagnostic_code,
            ))
        })
        .collect::<BTreeMap<_, _>>();
    let mut facts = Vec::new();
    for fact in report.facts.pub_use_fix_facts.iter() {
        let child_rel = normalize_rel_path(&fact.child_path);
        let parent_rel = normalize_rel_path(&fact.parent_path);
        let name = fact.child_item_name.as_str();
        let child = (child_rel.as_str(), fact.child_line, name);
        let parent = (parent_rel.as_str(), fact.parent_line, name);
        let (relative_path, line, diagnostic_code) = findings
            .get(&child)
            .map(|&code| (child.0, child.1, code))
            .or_else(|| {
                findings
                    .get(&parent)
                    .map(|&code| (parent.0, parent.1, code))
            })
            .unwrap_or((child.0, child.1, DiagnosticCode::SuspiciousPub));
        facts.push(PubUseFixFact {
            child_file:      selection.analysis_root.join(&child_rel),
            child_line:      fact.child_line,
            child_item_name: fact.child_item_name.clone(),
            parent_module:   selection.analysis_root.join(&parent_rel),
            parent_line:     fact.parent_line,
            child_module:    fact.child_module.clone(),
            finding:         FixSite {
                path: root.join(relative_path),
                line,
                diagnostic_code,
            },
        });
    }

    facts
}

fn analyze_pub_use_candidates(
    facts: &[PubUseFixFact],
    sources: &ParsedSources,
) -> Result<PubUseAnalysis> {
    let mut supported_plans = Vec::new();
    let mut skipped = 0usize;
    for fact in facts {
        let child_source = sources
            .source(&fact.child_file)
            .with_context(|| format!("failed to read {}", fact.child_file.display()))?;
        let parent_source = sources
            .source(&fact.parent_module)
            .with_context(|| format!("failed to read {}", fact.parent_module.display()))?;
        let Some(parent_export) = parent_boundary::resolve_parent_pub_use_export(
            &parent_source,
            fact.parent_line,
            &fact.child_module,
            &fact.child_item_name,
        )
        .with_context(|| {
            format!(
                "failed to resolve exported item from {}:{}",
                fact.parent_module.display(),
                fact.parent_line
            )
        })?
        else {
            skipped += 1;
            continue;
        };
        // `plan_module_imports` declines the parent edit alone when the included text can have
        // the exported name. The child edit does not compile without it (E0364).
        if sources
            .included_text(&fact.parent_module)
            .can_have_name(&[], &parent_export.exported_name)
        {
            skipped += 1;
            continue;
        }

        let source_root = facade_redirect::find_source_root(&fact.parent_module)
            .context("failed to determine src root for parent module")?;

        let module_map = sources.module_map(&source_root);
        let parent_module_path = match module_map
            .file_module_path(&source_root, &fact.parent_module)
            .context("failed to determine parent module path")?
        {
            FileModulePath::Known(module_path) => module_path,
            FileModulePath::SeveralParents => {
                skipped += 1;
                continue;
            },
        };
        let mut target_item_path = parent_module_path.clone();
        target_item_path.push(fact.child_module.clone());
        target_item_path.push(fact.child_item_name.clone());

        let parent_boundary = parent_export.boundary(fact.parent_module.clone());
        let candidate = PubUseCandidate {
            child_file: fact.child_file.clone(),
            child_line: fact.child_line,
            child_module: fact.child_module.clone(),
            exported_name: parent_export.exported_name,
            parent_module_path,
            target_item_path,
        };
        match screen_candidate(candidate, &fact.child_item_name, child_source.text())? {
            CandidateScreening::Accept(narrowable) => {
                let mut plan = build_validated_plan(narrowable, parent_boundary)?;
                plan.child_narrowing.finding = Some(fact.finding.clone());
                supported_plans.push(plan);
            },
            // `CandidateScreening::Skip` increments `skipped`: a screened-out candidate still
            // reaches the user as a skip because the finding advertised `FixSupport::PubUse`;
            // silently dropping it would report "applied 0 pub use fix(es)" with no explanation.
            CandidateScreening::Skip => skipped += 1,
        }
    }

    Ok(PubUseAnalysis {
        supported_plans,
        skipped,
    })
}

fn screen_candidate(
    candidate: PubUseCandidate,
    child_item: &str,
    child_source: &str,
) -> Result<CandidateScreening> {
    let export_match = if candidate.exported_name == child_item {
        CandidateExportMatch::Matches
    } else {
        CandidateExportMatch::Mismatch
    };
    let child_visibility = child_visibility_state(child_source, candidate.child_line)?;

    Ok(match (export_match, child_visibility) {
        (CandidateExportMatch::Matches, ChildVisibilityState::PlainPub(bare_pub_keyword)) => {
            CandidateScreening::Accept(NarrowablePubUseCandidate {
                candidate,
                bare_pub_keyword,
            })
        },
        _ => CandidateScreening::Skip,
    })
}

fn build_validated_plan(
    narrowable_pub_use_candidate: NarrowablePubUseCandidate,
    parent_boundary: ParentBoundaryKey,
) -> Result<ValidatedPubUsePlan> {
    let NarrowablePubUseCandidate {
        candidate,
        bare_pub_keyword,
    } = narrowable_pub_use_candidate;
    let child_narrowing_use_fix = UseFix {
        path:         candidate.child_file.clone(),
        start:        bare_pub_keyword.start,
        end:          bare_pub_keyword.end,
        replacement:  "pub(super)".to_string(),
        import_group: None,
        finding:      None,
    };
    Ok(ValidatedPubUsePlan {
        parent_boundary:    ParentModuleFile::new(parent_boundary)?,
        child_file:         candidate.child_file,
        child_module:       candidate.child_module,
        exported_name:      candidate.exported_name,
        parent_module_path: candidate.parent_module_path,
        target_item_path:   candidate.target_item_path,
        child_narrowing:    child_narrowing_use_fix,
    })
}

fn child_visibility_state(source: &str, line: usize) -> Result<ChildVisibilityState> {
    let line_span = SourceLines::new(source)
        .line_span(line)
        .context("failed to compute child item line span")?;
    Ok(
        find_bare_pub_keyword(&source[line_span.0..line_span.1], line_span.0)
            .map_or(ChildVisibilityState::NarrowerThanPub, |bare_pub_keyword| {
                ChildVisibilityState::PlainPub(bare_pub_keyword)
            }),
    )
}

/// Locates a `pub` keyword that stands alone as the whole visibility
/// annotation. A following `(` means the declaration is already restricted,
/// whether it is written tight (`pub(crate)`) or spaced (`pub (crate)`), and
/// nothing at all after the keyword means the item body starts on the next
/// line — `pub\nstruct Thing;` is still a bare `pub` declaration.
fn find_bare_pub_keyword(line_text: &str, line_start: usize) -> Option<BarePubKeyword> {
    let mut search_from = 0usize;
    while let Some(offset) = line_text[search_from..].find("pub") {
        let start = search_from + offset;
        let end = start + "pub".len();
        let extends_a_longer_identifier = line_text[..start]
            .chars()
            .next_back()
            .is_some_and(|character| character.is_alphanumeric() || character == '_');
        let keyword_ends_here = line_text[end..]
            .chars()
            .next()
            .is_none_or(char::is_whitespace);
        let restriction_follows = line_text[end..].trim_start().starts_with('(');
        if !extends_a_longer_identifier && keyword_ends_here && !restriction_follows {
            return Some(BarePubKeyword {
                start: line_start + start,
                end:   line_start + end,
            });
        }
        search_from = end;
    }
    None
}

fn group_parent_pub_use_plans(
    plans: &[ValidatedPubUsePlan],
) -> BTreeMap<ParentBoundaryKey, ParentExports> {
    let mut groups = BTreeMap::<_, ParentExports>::new();
    for plan in plans {
        let group = groups
            .entry(plan.parent_boundary.boundary().clone())
            .or_default();
        group
            .exports
            .push((plan.child_module.clone(), plan.exported_name.clone()));
        if group.finding.is_none() {
            group.finding.clone_from(&plan.child_narrowing.finding);
        }
    }
    groups
}

fn normalize_rel_path(path: impl AsRef<Path>) -> String {
    path.as_ref().to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;
    use std::path::PathBuf;
    use std::rc::Rc;

    use tempfile::tempdir;

    use super::BarePubKeyword;
    use super::NarrowablePubUseCandidate;
    use super::PubUseCandidate;
    use super::build_validated_plan;
    use super::group_parent_pub_use_plans;
    use super::scan_selection;
    use crate::config::GeneratedSourcesConfig;
    use crate::fixes::fixture_analysis;
    use crate::fixes::imports;
    use crate::fixes::pub_use_fixes::parent_boundary::ParentBoundaryKey;
    use crate::reporting::PubUseFixFact;
    use crate::reporting::Report;
    use crate::reporting::ReportFacts;
    use crate::rust_syntax::ParsedSources;
    use crate::rust_syntax::SourceOwnershipClassifier;
    use crate::support;

    const PARENT_FILE: &str = "src/parent/mod.rs";
    const CHILD_FILE: &str = "src/parent/child.rs";

    /// The files that the fix for the re-export of `child::Item` edits, and the number of skipped
    /// re-exports. Line 2 of `PARENT_FILE` is the re-export.
    struct ItemReexportScan {
        edited_files: BTreeSet<PathBuf>,
        skipped:      usize,
    }

    fn scan_item_reexport(files: &[(&str, &str)]) -> anyhow::Result<ItemReexportScan> {
        let temp = tempdir()?;
        let root = fs::canonicalize(temp.path())?;
        support::write_fixture_files(&root, files)?;
        let selection = fixture_analysis::fixture_selection(&root, &["src/lib.rs"]);
        let sources = Rc::new(ParsedSources::for_selection(&selection));
        let source_ownership = SourceOwnershipClassifier::for_selection(
            Rc::clone(&sources),
            &GeneratedSourcesConfig::default(),
            &selection,
        );
        let report = Report {
            facts: ReportFacts {
                pub_use_fix_facts: vec![PubUseFixFact {
                    child_path:      CHILD_FILE.to_string(),
                    child_line:      1,
                    child_item_name: "Item".to_string(),
                    parent_path:     PARENT_FILE.to_string(),
                    parent_line:     2,
                    child_module:    "child".to_string(),
                }]
                .into(),
                ..ReportFacts::default()
            },
            ..Report::default()
        };
        let scan = scan_selection(&selection, &report, &sources, &source_ownership)?;
        let plan = imports::plan_module_imports(
            scan.fixes.tagged().cloned().collect(),
            &sources,
            &selection.package_roots,
        )?;
        let edited_files = plan
            .fixes
            .iter()
            .map(|tagged| tagged.fix.path.strip_prefix(&root).map(Path::to_path_buf))
            .collect::<Result<_, _>>()?;
        Ok(ItemReexportScan {
            edited_files,
            skipped: scan.skipped,
        })
    }

    /// The planner declined only the parent edit. The child item then had `pub(super)`
    /// visibility below its re-export (E0364).
    #[test]
    fn a_name_of_the_parent_included_text_drops_the_parent_and_child_edits() -> anyhow::Result<()> {
        for (include, expected_files, skipped) in [
            (
                "include!(\"unrelated.rs\");\n",
                BTreeSet::from([PARENT_FILE, CHILD_FILE]),
                0,
            ),
            ("include!(\"comment.rs\");\n", BTreeSet::new(), 1),
            (
                "include!(concat!(env!(\"OUT_DIR\"), \"/table.rs\"));\n",
                BTreeSet::new(),
                1,
            ),
        ] {
            let parent = format!("mod child;\npub use child::Item;\n{include}");
            let scan = scan_item_reexport(&[
                ("src/lib.rs", "mod parent;\n"),
                (PARENT_FILE, parent.as_str()),
                (CHILD_FILE, "pub struct Item;\n"),
                ("src/parent/unrelated.rs", "const OTHER: u8 = 0;\n"),
                ("src/parent/comment.rs", "// Item\n"),
            ])?;
            assert_eq!(scan.skipped, skipped, "{include}");
            assert_eq!(
                scan.edited_files,
                expected_files.into_iter().map(PathBuf::from).collect(),
                "{include}"
            );
        }
        Ok(())
    }

    /// The path `parent::Item` can name the item of the block or the re-export.
    #[test]
    fn a_caller_that_a_block_can_hide_keeps_the_reexport() -> anyhow::Result<()> {
        for caller in [
            "use crate::parent;\nfn f() { mod parent { pub struct Item; } let _ = parent::Item; }\n",
            "use crate::parent;\nfn f() { make_parent!(); let _ = parent::Item; }\n",
        ] {
            let scan = scan_item_reexport(&[
                ("src/lib.rs", "mod parent;\n"),
                (
                    PARENT_FILE,
                    "mod child;\npub use child::Item;\nmod caller;\n",
                ),
                (CHILD_FILE, "pub struct Item;\n"),
                ("src/parent/caller.rs", caller),
            ])?;
            assert_eq!(scan.skipped, 1, "{caller}");
            assert_eq!(scan.edited_files, BTreeSet::new(), "{caller}");
        }
        Ok(())
    }

    #[test]
    fn plan_validation_preserves_narrowing_and_parent_export_groups() -> anyhow::Result<()> {
        let mut plans = Vec::new();
        for (name, start) in [("First", 0), ("Second", 30)] {
            let candidate = PubUseCandidate {
                child_file:         PathBuf::from("src/child.rs"),
                child_line:         1,
                child_module:       "child".to_string(),
                exported_name:      name.to_string(),
                parent_module_path: Vec::new(),
                target_item_path:   vec!["child".to_string(), name.to_string()],
            };
            let boundary = ParentBoundaryKey {
                parent_module: PathBuf::from("src/lib.rs"),
                item_start:    start,
                item_end:      start + 20,
            };
            let plan = build_validated_plan(
                NarrowablePubUseCandidate {
                    candidate,
                    bare_pub_keyword: BarePubKeyword { start: 0, end: 3 },
                },
                boundary.clone(),
            )?;
            assert_eq!(plan.parent_boundary.boundary(), &boundary);
            assert_eq!(plan.child_narrowing.path, PathBuf::from("src/child.rs"));
            assert_eq!(
                (plan.child_narrowing.start, plan.child_narrowing.end),
                (0, 3)
            );
            assert_eq!(plan.child_narrowing.replacement, "pub(super)");
            assert!(plan.child_narrowing.import_group.is_none());
            plans.push(plan);
        }
        let groups = group_parent_pub_use_plans(&plans);
        assert_eq!(groups.len(), 2);
        for plan in &plans {
            assert_eq!(
                groups[plan.parent_boundary.boundary()].exports,
                vec![(plan.child_module.clone(), plan.exported_name.clone())]
            );
        }
        Ok(())
    }
}
