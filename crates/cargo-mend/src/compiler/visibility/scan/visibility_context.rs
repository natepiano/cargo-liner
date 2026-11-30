use std::cell::RefCell;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;
use rustc_middle::middle::privacy::EffectiveVisibilities;
use rustc_middle::ty::TyCtxt;
use rustc_session::config::OutFileName;
use rustc_session::output;
use rustc_span::FileName;
use rustc_span::Span;
use rustc_span::def_id::CRATE_DEF_ID;
use rustc_span::def_id::LOCAL_CRATE;
use rustc_span::def_id::LocalDefId;
use serde_json::to_vec_pretty;

use super::module_mounts;
use super::visit;
use crate::compiler::cfg_excluded_references::CfgExcludedReferences;
use crate::compiler::constants::FINDINGS_SCHEMA_VERSION;
use crate::compiler::exposure::SignatureExposureCache;
#[cfg(feature = "test-counters")]
use crate::compiler::facade;
use crate::compiler::facade::ModuleSourceMap;
use crate::compiler::persistence;
use crate::compiler::persistence::FindingsSink;
use crate::compiler::persistence::StoredReport;
use crate::compiler::settings::DriverSettings;
use crate::compiler::source_cache;
use crate::compiler::source_cache::SourceCache;
use crate::compiler::visibility::field;
use crate::compiler::visibility::interface_ceiling;
use crate::compiler::visibility::interface_ceiling::InterfaceCeiling;
use crate::compiler::visibility::source;
use crate::compiler::visibility::use_sites;
use crate::compiler::visibility::use_sites::ParentFacadeAnalysis;
use crate::compiler::visibility::use_sites::ReexportIndex;
use crate::reporting::CompilerWarningFacts;

pub(in crate::compiler::visibility) struct VisibilityContext<'a, 'tcx> {
    pub tcx:                       TyCtxt<'tcx>,
    pub settings:                  &'a DriverSettings,
    pub source_root:               &'a Path,
    pub root_module:               &'a Path,
    pub effective_visibilities:    &'a EffectiveVisibilities,
    pub source_cache:              &'a SourceCache,
    /// Names written in source this compilation's `#[cfg]` configuration left
    /// out, so a narrowing is never derived from a caller set that is missing a
    /// consumer another configuration compiles.
    pub cfg_excluded_references:   &'a CfgExcludedReferences,
    pub public_visibility_targets: &'a FxHashSet<LocalDefId>,
    /// Per ADT, how far it may be widened before one of its trait impls leaves
    /// a narrower type in its interface. Absent means nothing caps it.
    pub interface_ceilings:        &'a FxHashMap<LocalDefId, InterfaceCeiling>,
    pub reexport_index:            &'a ReexportIndex,
    pub module_sources:            &'a ModuleSourceMap,
    parent_facade_analyses:        RefCell<FxHashMap<LocalDefId, Option<ParentFacadeAnalysis<'a>>>>,
    /// Shared by every `ExposureContext` built during the scan, so the exposure
    /// walk answers each item once for the whole crate rather than once per
    /// analyzed item.
    pub signature_exposure_cache:  SignatureExposureCache,
}

impl<'a> VisibilityContext<'a, '_> {
    pub(in crate::compiler::visibility) fn resolve_parent_facade(
        &self,
        item_def_id: LocalDefId,
    ) -> Option<ParentFacadeAnalysis<'a>> {
        #[cfg(feature = "test-counters")]
        facade::record_facade_resolution_request(item_def_id);
        let cached = self
            .parent_facade_analyses
            .borrow()
            .get(&item_def_id)
            .cloned();
        if let Some(parent_facade_analysis) = cached {
            return parent_facade_analysis;
        }

        #[cfg(feature = "test-counters")]
        facade::record_facade_resolution(item_def_id);
        let facade_subject = self.reexport_index.facade_subject(item_def_id);
        let parent_facade_analysis =
            self.reexport_index
                .parent_facade_analysis(self.tcx, item_def_id, facade_subject);
        self.parent_facade_analyses
            .borrow_mut()
            .insert(item_def_id, parent_facade_analysis.clone());
        parent_facade_analysis
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compiler::visibility) enum ItemCategory {
    Module,
    Declaration,
    Use,
}

pub(in crate::compiler::visibility) struct ItemInfo<'a> {
    pub def_id:          LocalDefId,
    pub file_path:       &'a Path,
    pub visibility_text: &'a str,
    pub kind_label:      Option<&'static str>,
    pub name:            Option<&'a str>,
    pub highlight_span:  Span,
    pub category:        ItemCategory,
    pub facade_subject:  LocalDefId,
}

/// Sources outside the analysis scope produce no report; successful persistence means the
/// report was written. Operational failures remain errors instead of becoming either state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compiler) enum FindingsPersistence {
    OutsideAnalysisScope,
    ReportWritten,
}

pub(in crate::compiler::visibility) fn collect_and_store_findings(
    tcx: TyCtxt<'_>,
    settings: &DriverSettings,
) -> Result<FindingsPersistence> {
    let crate_root_file = source::real_file_path(tcx, tcx.def_span(CRATE_DEF_ID))
        .context("failed to determine local crate root file")?;
    let Some(source_root) =
        source_cache::analysis_source_root_for(&crate_root_file, &settings.package_root)
    else {
        return Ok(FindingsPersistence::OutsideAnalysisScope);
    };

    let mut sink = FindingsSink::default();
    let crate_items = tcx.hir_crate_items(());
    let source_cache = build_source_cache(tcx, &crate_root_file)?;
    let cfg_excluded_references = CfgExcludedReferences::collect(tcx, &source_cache);
    let reexport_index = use_sites::reexport_index(tcx);
    let module_sources = ModuleSourceMap::new(tcx, &source_cache);
    let mut public_visibility_targets = FxHashSet::default();
    sink.use_sites = use_sites::collect_use_sites(tcx, &mut public_visibility_targets);
    let interface_ceilings = interface_ceiling::collect_interface_ceilings(tcx);
    let ctx = VisibilityContext {
        tcx,
        settings,
        source_root: &source_root,
        root_module: &crate_root_file,
        effective_visibilities: tcx.effective_visibilities(()),
        source_cache: &source_cache,
        cfg_excluded_references: &cfg_excluded_references,
        public_visibility_targets: &public_visibility_targets,
        interface_ceilings: &interface_ceilings,
        reexport_index: &reexport_index,
        module_sources: &module_sources,
        parent_facade_analyses: RefCell::new(FxHashMap::default()),
        signature_exposure_cache: SignatureExposureCache::default(),
    };

    let mut source_files = BTreeSet::new();
    for item_id in crate_items.free_items() {
        let item = tcx.hir_item(item_id);
        if let Some(path) = source::real_file_path(tcx, item.span) {
            source_files.insert(path.to_string_lossy().into_owned());
        }
        visit::visit_item(&ctx, item, &mut sink)?;
        field::check_item(&ctx, item, &mut sink)?;
    }

    for item_id in crate_items.impl_items() {
        visit::visit_impl_item(&ctx, tcx.hir_impl_item(item_id), &mut sink)?;
    }

    for item_id in crate_items.foreign_items() {
        visit::visit_foreign_item(&ctx, tcx.hir_foreign_item(item_id), &mut sink)?;
    }

    sink.module_mount_facts = module_mounts::collect_module_mounts(tcx, &crate_root_file);

    let output_path = report_path(tcx)?;
    let stored_crate_root = if crate_root_file.is_absolute() {
        crate_root_file.clone()
    } else {
        settings.config_root.join(&crate_root_file)
    };
    sort_and_dedupe(&mut sink);

    let report = StoredReport {
        version:                    FINDINGS_SCHEMA_VERSION,
        analysis_fingerprint:       settings.analysis_fingerprint.clone(),
        scope_fingerprint:          settings.scope_fingerprint.clone(),
        package_root:               settings.package_root.to_string_lossy().into_owned(),
        crate_root_file:            stored_crate_root.to_string_lossy().into_owned(),
        config_fingerprint:         settings.config_fingerprint.clone(),
        source_files:               source_files.into_iter().collect(),
        findings:                   sink.findings,
        visibility_constraints:     sink.visibility_constraints,
        pub_use_fix_facts:          sink.pub_use_fix_facts,
        subtree_reexport_fix_facts: sink.subtree_reexport_fix_facts,
        module_mount_facts:         sink.module_mount_facts,
        all_features_coverage:      source_cache.all_features_coverage(),
        compiler_warning_facts:     CompilerWarningFacts::None,
        use_sites:                  sink.use_sites.into_use_sites(),
    };
    fs::write(&output_path, to_vec_pretty(&report)?)
        .with_context(|| format!("failed to write findings file {}", output_path.display()))?;
    Ok(FindingsPersistence::ReportWritten)
}

/// Orders the sink's findings by source position so the stored report is
/// reproducible, then drops the duplicates that separate scans of the same
/// item produce.
fn sort_and_dedupe(sink: &mut FindingsSink) {
    sink.findings.sort_by(|a, b| {
        (
            &a.path,
            a.line,
            a.column,
            &a.diagnostic_code,
            &a.item,
            &a.message,
        )
            .cmp(&(
                &b.path,
                b.line,
                b.column,
                &b.diagnostic_code,
                &b.item,
                &b.message,
            ))
    });
    sink.findings.dedup_by(|a, b| {
        a.diagnostic_code == b.diagnostic_code
            && a.path == b.path
            && a.line == b.line
            && a.column == b.column
            && a.message == b.message
            && a.item == b.item
    });
    sink.visibility_constraints.sort();
    sink.visibility_constraints.dedup();
}

/// Where this compilation's `StoredReport` is written: beside the `.rmeta` rustc
/// emits for the unit, as `persistence::report_path_for_metadata` names it.
fn report_path(tcx: TyCtxt<'_>) -> Result<PathBuf> {
    match output::filename_for_metadata(tcx.sess, tcx.output_filenames(())) {
        OutFileName::Real(metadata_path) => {
            Ok(persistence::report_path_for_metadata(&metadata_path))
        },
        OutFileName::Stdout => {
            bail!("crate metadata is written to stdout, so there is no path for the findings file")
        },
    }
}

fn build_source_cache(tcx: TyCtxt<'_>, crate_root_file: &Path) -> Result<SourceCache> {
    let source_map = tcx.sess.source_map();
    let crate_source_files = source_map
        .files()
        .iter()
        .filter(|source_file| source_file.cnum == LOCAL_CRATE)
        .filter_map(|source_file| {
            let FileName::Real(real_file_name) = &source_file.name else {
                return None;
            };
            real_file_name.local_path()
        })
        .filter(|path| path.extension().and_then(OsStr::to_str) == Some("rs"))
        .map(|path| fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path)))
        .collect::<Vec<_>>();
    SourceCache::build_crate(crate_root_file, &crate_source_files)
}

#[cfg(all(test, feature = "test-counters"))]
mod counter_tests {
    use std::fs;
    use std::path::Path;
    use std::path::PathBuf;

    use anyhow::Context;
    use anyhow::Result;
    use anyhow::anyhow;
    use rustc_driver::Callbacks;
    use rustc_driver::Compilation;
    use rustc_hir::def::DefKind;
    use rustc_hir::def::Res;
    use rustc_interface::interface::Compiler;
    use rustc_middle::ty::TyCtxt;
    use rustc_span::def_id::CRATE_DEF_ID;
    use rustc_span::def_id::LocalDefId;
    use tempfile::tempdir;

    use super::collect_and_store_findings;
    use crate::compiler::facade;
    use crate::compiler::persistence;
    use crate::compiler::persistence::StoredReport;
    use crate::compiler::settings;
    use crate::compiler::settings::DriverSettings;
    use crate::compiler::visibility::use_sites;
    use crate::config::DiagnosticCode;
    use crate::config::VisibilityConfig;

    #[test]
    fn facade_counters_bound_resolution_and_occurrence_usage_scans() -> Result<()> {
        let temp = tempdir()?;
        write_fixture(temp.path())?;
        let source = temp.path().join("src/main.rs");
        let target_directory = temp.path().join("target");
        fs::create_dir_all(&target_directory)?;
        let output = target_directory.join("fixture.rmeta");
        let driver_settings = DriverSettings {
            config_root:          temp.path().to_path_buf(),
            visibility_config:    VisibilityConfig::default(),
            config_fingerprint:   String::from("test"),
            analysis_fingerprint: settings::current_analysis_fingerprint(),
            scope_fingerprint:    String::from("scope"),
            analyzing_dir:        target_directory.join("mend-analyzing"),
            package_root:         temp.path().to_path_buf(),
        };
        let arguments = vec![
            String::from("rustc"),
            source.display().to_string(),
            String::from("--crate-name"),
            String::from("facade_counter_fixture"),
            String::from("--edition=2024"),
            String::from("--emit=metadata"),
            String::from("-o"),
            output.display().to_string(),
        ];
        let mut callbacks = CounterAssertions {
            driver_settings,
            report_path: persistence::report_path_for_metadata(&output),
            result: None,
        };
        let _ = rustc_driver::catch_with_exit_code(|| {
            rustc_driver::run_compiler(&arguments, &mut callbacks);
        });

        callbacks.result.context("counter assertions did not run")?
    }

    fn write_fixture(root: &Path) -> Result<()> {
        fs::create_dir_all(root.join("src/a/b/c"))?;
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"facade-counter-fixture\"\nversion = \"0.1.0\"\n\
             edition = \"2024\"\n",
        )?;
        fs::write(root.join("src/main.rs"), "mod a;\nfn main() {}\n")?;
        fs::write(root.join("src/a.rs"), "mod b;\n")?;
        fs::write(root.join("src/a/b.rs"), "mod c;\n")?;
        fs::write(
            root.join("src/a/b/c.rs"),
            "mod blocked_child;\nmod consumer;\nmod glob_child;\nmod review_child;\n\
             pub(super) use blocked_child::*;\npub(super) use glob_child::*;\n\
             pub(crate) use review_child::Reviewed;\n",
        )?;
        fs::write(
            root.join("src/a/b/c/blocked_child.rs"),
            "pub(crate) struct Blocked;\n",
        )?;
        fs::write(
            root.join("src/a/b/c/consumer.rs"),
            "use super::{Reviewed, Second};\nfn use_exports(_: Reviewed, _: Second) {}\n",
        )?;
        fs::write(
            root.join("src/a/b/c/glob_child.rs"),
            "pub struct First;\npub struct Second;\n",
        )?;
        fs::write(
            root.join("src/a/b/c/review_child.rs"),
            "pub struct Reviewed;\npub struct Exposed;\n\
             impl Reviewed { pub fn expose(_: Exposed) {} }\n",
        )?;
        Ok(())
    }

    struct CounterAssertions {
        driver_settings: DriverSettings,
        report_path:     PathBuf,
        result:          Option<Result<()>>,
    }

    impl Callbacks for CounterAssertions {
        fn after_analysis(&mut self, _: &Compiler, tcx: TyCtxt<'_>) -> Compilation {
            self.result = Some(assert_counter_behavior(
                tcx,
                &self.driver_settings,
                &self.report_path,
            ));
            Compilation::Stop
        }
    }

    fn assert_counter_behavior(
        tcx: TyCtxt<'_>,
        driver_settings: &DriverSettings,
        report_path: &Path,
    ) -> Result<()> {
        facade::reset_performance_counters();
        collect_and_store_findings(tcx, driver_settings).context("collect visibility findings")?;

        let crate_module = CRATE_DEF_ID;
        let a_module = child_module(tcx, crate_module, "a")?;
        let b_module = child_module(tcx, a_module, "b")?;
        let c_module = child_module(tcx, b_module, "c")?;
        let review_child = child_module(tcx, c_module, "review_child")?;
        let blocked_child = child_module(tcx, c_module, "blocked_child")?;
        let glob_child = child_module(tcx, c_module, "glob_child")?;
        let reviewed = child_item(tcx, review_child, "Reviewed")?;
        let blocked = child_item(tcx, blocked_child, "Blocked")?;
        let first = child_item(tcx, glob_child, "First")?;
        let second = child_item(tcx, glob_child, "Second")?;
        let index = use_sites::reexport_index(tcx);
        let review_analysis = index
            .parent_facade_analysis(tcx, reviewed, reviewed)
            .context("missing reviewed facade analysis")?;
        let reviewed_occurrence = review_analysis.nearest.selected;
        let blocked_analysis = index
            .parent_facade_analysis(tcx, blocked, blocked)
            .context("missing blocked facade analysis")?;
        let blocked_occurrence = blocked_analysis.nearest.selected;
        let first_analysis = index
            .parent_facade_analysis(tcx, first, first)
            .context("missing first glob facade analysis")?;
        let first_occurrence = first_analysis.nearest.selected;
        let second_analysis = index
            .parent_facade_analysis(tcx, second, second)
            .context("missing second glob facade analysis")?;
        let second_occurrence = second_analysis.nearest.selected;

        assert_eq!(facade::facade_resolution_count(reviewed), 1);
        assert!(facade::facade_resolution_request_count(reviewed) >= 2);
        assert_eq!(facade::facade_resolution_count(blocked), 1);
        assert_eq!(facade::facade_resolution_count(first), 1);
        assert_eq!(facade::facade_resolution_count(second), 1);
        assert_eq!(reviewed_occurrence.export_names, ["Reviewed"]);
        assert_eq!(
            facade::facade_usage_scan_count(reviewed_occurrence.use_def_id),
            1
        );
        assert_eq!(
            facade::facade_usage_scan_count(blocked_occurrence.use_def_id),
            0
        );
        assert_eq!(first_occurrence.use_def_id, second_occurrence.use_def_id);
        assert_eq!(first_occurrence.export_names, ["First", "Second"]);
        assert_eq!(
            facade::facade_usage_scan_count(first_occurrence.use_def_id),
            1
        );
        assert_usage_findings(report_path)?;
        Ok(())
    }

    #[derive(PartialEq, Eq)]
    enum FindingPresence {
        Present,
        Absent,
    }

    fn finding_presence(
        report: &StoredReport,
        diagnostic_code: DiagnosticCode,
        item: &str,
    ) -> FindingPresence {
        if report.findings.iter().any(|finding| {
            finding.diagnostic_code == diagnostic_code && finding.item.as_deref() == Some(item)
        }) {
            FindingPresence::Present
        } else {
            FindingPresence::Absent
        }
    }

    fn assert_usage_findings(report_path: &Path) -> Result<()> {
        let report_bytes = fs::read(report_path)
            .with_context(|| format!("read counter report {}", report_path.display()))?;
        let report: StoredReport = serde_json::from_slice(&report_bytes)?;
        if !report
            .findings
            .iter()
            .any(|finding| finding.diagnostic_code == DiagnosticCode::InternalParentPubUseFacade)
        {
            return Err(anyhow!(
                "missing internal parent facade finding: {:?}",
                report.findings
            ));
        }
        let first = finding_presence(&report, DiagnosticCode::SuspiciousPub, "struct First");
        let second = finding_presence(&report, DiagnosticCode::SuspiciousPub, "struct Second");
        if (first, second) != (FindingPresence::Present, FindingPresence::Absent) {
            return Err(anyhow!(
                "glob usage was not attributed by export name: {:?}",
                report.findings
            ));
        }
        Ok(())
    }

    fn child_module(tcx: TyCtxt<'_>, parent: LocalDefId, name: &str) -> Result<LocalDefId> {
        tcx.module_children_local(parent)
            .iter()
            .find_map(|child| match child.res {
                Res::Def(DefKind::Mod, def_id) if child.ident.name.as_str() == name => {
                    def_id.as_local()
                },
                _ => None,
            })
            .ok_or_else(|| anyhow!("missing module {name}"))
    }

    fn child_item(tcx: TyCtxt<'_>, parent: LocalDefId, name: &str) -> Result<LocalDefId> {
        tcx.module_children_local(parent)
            .iter()
            .find_map(|child| match child.res {
                Res::Def(_, def_id) if child.ident.name.as_str() == name => def_id.as_local(),
                _ => None,
            })
            .ok_or_else(|| anyhow!("missing item {name}"))
    }
}

#[cfg(test)]
mod state_tests {
    use std::cell::RefCell;
    use std::fs;
    use std::path::Path;
    use std::path::PathBuf;

    use anyhow::Context;
    use anyhow::Result;
    use rustc_driver::Callbacks;
    use rustc_driver::Compilation;
    use rustc_interface::interface::Compiler;
    use rustc_middle::ty::TyCtxt;
    use tempfile::tempdir;

    use super::FindingsPersistence;
    use super::ItemCategory;
    use super::ItemInfo;
    use super::VisibilityContext;
    use super::build_source_cache;
    use super::collect_and_store_findings;
    use crate::compiler::cfg_excluded_references::CfgExcludedReferences;
    use crate::compiler::exposure::SignatureExposureCache;
    use crate::compiler::facade::ModuleSourceMap;
    use crate::compiler::persistence;
    use crate::compiler::persistence::FindingsSink;
    use crate::compiler::settings;
    use crate::compiler::settings::DriverSettings;
    use crate::compiler::visibility::annotation::VisibilityAnnotation;
    use crate::compiler::visibility::interface_ceiling;
    use crate::compiler::visibility::scan;
    use crate::compiler::visibility::scan::AnnotationHandling;
    use crate::compiler::visibility::source;
    use crate::compiler::visibility::use_sites;
    use crate::config::VisibilityConfig;

    #[test]
    fn annotation_handling_and_persistence_preserve_distinct_outcomes() -> Result<()> {
        let temp = tempdir()?;
        fs::create_dir_all(temp.path().join("src"))?;
        fs::write(
            temp.path().join("Cargo.toml"),
            concat!(
                "[package]\nname = \"state-fixture\"\nversion = \"0.1.0\"\n",
                "edition = \"2024\"\n",
            ),
        )?;
        let source = temp.path().join("src/main.rs");
        fs::write(
            &source,
            concat!(
                "mod owner {\n",
                "    pub(crate) struct Emitted;\n",
                "    pub(crate) struct Suppressed;\n",
                "    pub struct Public;\n",
                "    #[cfg(feature = \"optional\")] fn excluded(_: Suppressed) {}\n",
                "}\nfn main() {}\n",
            ),
        )?;
        let output = temp.path().join("fixture.rmeta");
        let settings = DriverSettings {
            config_root:          temp.path().to_path_buf(),
            visibility_config:    VisibilityConfig::default(),
            config_fingerprint:   String::from("test"),
            analysis_fingerprint: settings::current_analysis_fingerprint(),
            scope_fingerprint:    String::from("scope"),
            analyzing_dir:        temp.path().join("mend-analyzing"),
            package_root:         temp.path().to_path_buf(),
        };
        let arguments = vec![
            String::from("rustc"),
            source.display().to_string(),
            String::from("--crate-name=state_fixture"),
            String::from("--edition=2024"),
            String::from("--emit=metadata"),
            String::from("-o"),
            output.display().to_string(),
        ];
        let mut callbacks = StateAssertions {
            settings,
            source,
            report: persistence::report_path_for_metadata(&output),
            result: None,
        };
        let _ = rustc_driver::catch_with_exit_code(|| {
            rustc_driver::run_compiler(&arguments, &mut callbacks);
        });
        callbacks.result.context("state assertions did not run")?
    }

    struct StateAssertions {
        settings: DriverSettings,
        source:   PathBuf,
        report:   PathBuf,
        result:   Option<Result<()>>,
    }

    impl Callbacks for StateAssertions {
        fn after_analysis(&mut self, _: &Compiler, tcx: TyCtxt<'_>) -> Compilation {
            self.result = Some((|| {
                assert_persistence(tcx, &self.settings, &self.report)?;
                assert_annotation_handling(tcx, &self.settings, &self.source)
            })());
            Compilation::Stop
        }
    }

    fn assert_persistence(tcx: TyCtxt<'_>, settings: &DriverSettings, report: &Path) -> Result<()> {
        let mut outside = settings.clone();
        outside.package_root = settings.package_root.join("unrequested-package");
        assert_eq!(
            collect_and_store_findings(tcx, &outside)?,
            FindingsPersistence::OutsideAnalysisScope,
        );
        assert!(!report.exists());
        assert_eq!(
            collect_and_store_findings(tcx, settings)?,
            FindingsPersistence::ReportWritten,
        );
        let bytes = fs::read(report)?;
        assert_eq!(
            collect_and_store_findings(tcx, settings)?,
            FindingsPersistence::ReportWritten,
        );
        assert_eq!(fs::read(report)?, bytes);
        fs::remove_file(report)?;
        fs::create_dir(report)?;
        let failure = match collect_and_store_findings(tcx, settings) {
            Ok(FindingsPersistence::OutsideAnalysisScope | FindingsPersistence::ReportWritten) => {
                anyhow::bail!("writing a report over a directory must fail");
            },
            Err(failure) => failure,
        };
        assert!(
            failure
                .to_string()
                .contains("failed to write findings file")
        );
        fs::remove_dir(report)?;
        Ok(())
    }

    fn assert_annotation_handling(
        tcx: TyCtxt<'_>,
        settings: &DriverSettings,
        crate_root: &Path,
    ) -> Result<()> {
        let source_root = crate_root.parent().context("source root")?;
        let source_cache = build_source_cache(tcx, crate_root)?;
        let cfg_excluded_references = CfgExcludedReferences::collect(tcx, &source_cache);
        let reexport_index = use_sites::reexport_index(tcx);
        let module_sources = ModuleSourceMap::new(tcx, &source_cache);
        let mut public_visibility_targets = rustc_hash::FxHashSet::default();
        use_sites::collect_use_sites(tcx, &mut public_visibility_targets);
        let interface_ceilings = interface_ceiling::collect_interface_ceilings(tcx);
        let ctx = VisibilityContext {
            tcx,
            settings,
            source_root,
            root_module: crate_root,
            effective_visibilities: tcx.effective_visibilities(()),
            source_cache: &source_cache,
            cfg_excluded_references: &cfg_excluded_references,
            public_visibility_targets: &public_visibility_targets,
            interface_ceilings: &interface_ceilings,
            reexport_index: &reexport_index,
            module_sources: &module_sources,
            parent_facade_analyses: RefCell::default(),
            signature_exposure_cache: SignatureExposureCache::default(),
        };
        let mut checked = 0;
        for item_id in tcx.hir_crate_items(()).free_items() {
            let item = tcx.hir_item(item_id);
            let def_id = item.owner_id.def_id;
            let Some(name) = tcx.opt_item_name(def_id.to_def_id()) else {
                continue;
            };
            let expected = match name.as_str() {
                "Emitted" => (AnnotationHandling::Handled, 1),
                "Suppressed" => (AnnotationHandling::Handled, 0),
                "Public" => (AnnotationHandling::Continue, 0),
                _ => continue,
            };
            let text = source::visibility_text(tcx, item.vis_span)?.context("visibility text")?;
            let annotation = VisibilityAnnotation::from_item(&text, def_id, tcx)
                .context("annotated fixture declaration")?;
            let info = ItemInfo {
                def_id,
                file_path: crate_root,
                visibility_text: &text,
                kind_label: Some("struct"),
                name: Some(name.as_str()),
                highlight_span: item.span,
                category: ItemCategory::Declaration,
                facade_subject: def_id,
            };
            let mut sink = FindingsSink::default();
            assert_eq!(
                scan::record_forbidden_visibility_annotation(
                    &ctx,
                    &info,
                    &annotation,
                    None,
                    &mut sink,
                )?,
                expected.0,
            );
            assert_eq!(sink.findings.len(), expected.1, "{name}");
            checked += 1;
        }
        assert_eq!(checked, 3);
        Ok(())
    }
}
