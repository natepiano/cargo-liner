use std::collections::BTreeSet;
use std::path::Path;

use anyhow::Context;
use anyhow::Result;

use super::in_body_use_finder;
use crate::compiler::SOURCE_DIR_SRC;
use crate::fixes::imports::ModuleContext;
use crate::fixes::imports::ModuleImports;
use crate::fixes::imports::UseFix;
use crate::fixes::imports::ValidatedFixSet;
use crate::fixes::prefer_module_import::CrateSources;
use crate::reporting::Finding;
use crate::rust_syntax::ParsedSources;
use crate::selection::Selection;

pub(crate) struct ImportsAtTopScan {
    pub findings: Vec<Finding>,
    pub fixes:    ValidatedFixSet,
}

pub(crate) fn scan_selection(
    selection: &Selection,
    parsed_sources: &ParsedSources,
) -> Result<ImportsAtTopScan> {
    let mut all_findings = Vec::new();
    let mut all_fixes = Vec::new();
    for package_root in &selection.package_roots {
        let source_root = package_root.join(SOURCE_DIR_SRC);
        let crate_sources = CrateSources {
            source_root: &source_root,
            sources:     parsed_sources,
        };
        let external_crates = selection.external_crates(package_root);
        for path in ModuleImports::source_files(parsed_sources, package_root) {
            let ModuleContext::Known(module) =
                ModuleImports::file_module(parsed_sources, &selection.package_roots, &path)
            else {
                continue;
            };
            let (findings, fixes) = scan_file(
                selection.analysis_root.as_path(),
                &path,
                crate_sources,
                &external_crates,
                &module,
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
    Ok(ImportsAtTopScan {
        findings: all_findings,
        fixes:    ValidatedFixSet::try_from((all_fixes, parsed_sources))?,
    })
}

fn scan_file(
    analysis_root: &Path,
    path: &Path,
    crate_sources: CrateSources<'_>,
    external_crates: &BTreeSet<String>,
    module: &[String],
) -> Result<(Vec<Finding>, Vec<UseFix>)> {
    let parsed_sources = crate_sources.sources;
    if parsed_sources.is_included(path) {
        return Ok((Vec::new(), Vec::new()));
    }
    let parsed_source = parsed_sources
        .source(path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let file = parsed_source
        .syntax()
        .with_context(|| format!("failed to parse {}", path.display()))?;
    let display_path = parsed_sources.display_path(analysis_root, path);

    in_body_use_finder::scan_at_module(
        file,
        parsed_source.text(),
        path,
        &display_path,
        module,
        crate_sources,
        external_crates,
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use crate::fixes::fixture_analysis;
    use crate::fixes::imports::ImportSource;
    use crate::fixes::prefer_module_import::CrateSources;
    use crate::rust_syntax::ParsedSources;
    #[cfg(unix)]
    use crate::selection::Selection;
    #[cfg(unix)]
    use crate::selection::SelectionScope;
    use crate::support;

    #[test]
    fn file_scan_keeps_diagnostic_bytes_with_one_checked_index() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("lib.rs");
        let line = "fn f() { /* é */ use crate::a::Thing; }";
        std::fs::write(&path, format!("// header\n{line}\n"))?;
        let before = ImportSource::construction_count();
        let crate_sources = CrateSources {
            source_root: dir.path(),
            sources:     &ParsedSources::default(),
        };
        let (findings, fixes) =
            super::scan_file(dir.path(), &path, crate_sources, &BTreeSet::new(), &[])?;
        assert_eq!(ImportSource::construction_count() - before, 1);
        assert_eq!(findings[0].source_line, line);
        assert_eq!(findings[0].path, "lib.rs");
        assert_eq!(fixes[0].replacement, "use crate::a::Thing;\n");
        #[cfg(unix)]
        assert_declared_symlink_import(line)?;
        Ok(())
    }

    /// The fixes of `scan_selection` change `src/lib.rs` from `source` to `expected`.
    fn assert_library_moved(
        source: &str,
        expected: &str,
        files: &[(&str, &str)],
    ) -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = std::fs::canonicalize(dir.path())?;
        support::write_fixture_files(&root, files)?;
        support::write_fixture_files(&root, &[("src/lib.rs", source)])?;
        let selection = fixture_analysis::fixture_selection(&root, &["src/lib.rs"]);
        let scanned = super::scan_selection(&selection, &ParsedSources::for_selection(&selection))?;
        crate::fixes::imports::apply_fixes(&scanned.fixes)?;
        assert_eq!(
            std::fs::read_to_string(root.join("src/lib.rs"))?,
            expected,
            "{source}"
        );
        Ok(())
    }

    /// The child file `inner.rs` got the moved `Result` through its glob.
    #[test]
    fn a_child_file_with_a_glob_keeps_the_import() -> anyhow::Result<()> {
        let source = "mod inner;\nmod tools { pub struct Result; }\nfn f() { use crate::tools::Result; let _: Result; }\n";
        for files in [
            &[(
                "src/inner.rs",
                "use super::*;\nfn g() -> Result<(), ()> { Ok(()) }\n",
            )][..],
            &[
                ("src/inner.rs", "mod deep;\n"),
                (
                    "src/inner/deep.rs",
                    "use super::super::*;\nfn g() -> Result<(), ()> { Ok(()) }\n",
                ),
            ],
        ] {
            assert_library_moved(source, source, files)?;
        }
        Ok(())
    }

    /// The glob of `names` leads to the target module. The globs of `Shape` and `config` do not.
    #[test]
    fn a_glob_keeps_the_import_only_when_it_leads_to_the_target() -> anyhow::Result<()> {
        let source = "mod inner;\nmod names { pub use super::*; }\nmod config {}\nenum Shape { Square }\nmod tools { pub struct Result; }\nfn f() { use crate::tools::Result; let _: Result; }\n";
        let moved = format!(
            "use crate::tools::Result;\n{}",
            source.replace("use crate::tools::Result;", "")
        );
        for (imports, expected) in [
            ("use super::names::*;", source),
            ("use super::config::*;", moved.as_str()),
            ("use super::Shape::*;", moved.as_str()),
            ("use super::Shape;\nuse self::Shape::*;", moved.as_str()),
        ] {
            let inner = format!("{imports}\nfn g() -> Result<(), ()> {{ Ok(()) }}\n");
            assert_library_moved(source, expected, &[("src/inner.rs", inner.as_str())])?;
        }
        Ok(())
    }

    /// The glob names the target module by a re-export, a private import or a raw name.
    #[test]
    fn a_glob_through_a_different_path_of_the_target_keeps_the_import() -> anyhow::Result<()> {
        for source in [
            "mod tools { pub struct Result; }\npub(crate) use target as alias;\nmod target {\n    fn f() { use crate::tools::Result; let _: Result; }\n    mod inner { use crate::alias::*; fn g() -> Result<(), ()> { Ok(()) } }\n}\n",
            "mod tools { pub struct Result; }\nuse target as alias;\nmod target {\n    fn f() { use crate::tools::Result; let _: Result; }\n    mod inner { use crate::alias::*; fn g() -> Result<(), ()> { Ok(()) } }\n}\n",
            "mod tools { pub struct Result; }\nmod r#async {\n    fn f() { use crate::tools::Result; let _: Result; }\n    mod names { pub use crate::r#async::*; }\n    mod inner { use super::names::*; fn g() -> Result<(), ()> { Ok(()) } }\n}\n",
        ] {
            assert_library_moved(source, source, &[])?;
        }
        Ok(())
    }

    /// A variable cannot hide `config`, because `config` is only a module. The child files use
    /// their own names.
    #[test]
    fn a_module_import_moves_past_a_variable_of_its_name() -> anyhow::Result<()> {
        assert_library_moved(
            "mod inner;\nmod config { pub fn load() {} }\nmod outer { fn f(config: u8) { use crate::config; config::load(); run(config); } }\nfn g(config: u8) -> u8 { config }\n",
            "mod inner;\nmod config { pub fn load() {} }\nmod outer { use crate::config;\nfn f(config: u8) {  config::load(); run(config); } }\nfn g(config: u8) -> u8 { config }\n",
            &[("src/inner.rs", "fn g() -> Result<(), ()> { Ok(()) }\n")],
        )
    }

    #[cfg(unix)]
    fn assert_declared_symlink_import(line: &str) -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        std::fs::create_dir(root.join("src"))?;
        std::fs::write(root.join("src/lib.rs"), "mod alias;\n")?;
        let path = root.join("external.rs");
        std::fs::write(&path, format!("// header\n{line}\n"))?;
        std::os::unix::fs::symlink(&path, root.join("src/alias.rs"))?;
        let selection = Selection {
            manifest_path:    root.join("Cargo.toml"),
            manifest_dir:     root.to_path_buf(),
            workspace_root:   root.to_path_buf(),
            target_directory: root.join("target"),
            analysis_root:    root.to_path_buf(),
            scope:            SelectionScope::SinglePackage,
            package_roots:    vec![root.to_path_buf()],
            packages:         Vec::new(),
        };
        let sources = ParsedSources::for_selection(&selection);
        let scanned = super::scan_selection(&selection, &sources)?;
        assert_eq!(
            scanned.findings.len(),
            1,
            "the declared symlink retains its module"
        );
        crate::fixes::imports::apply_fixes(&scanned.fixes)?;
        assert_eq!(
            std::fs::read_to_string(path)?,
            "// header\nuse crate::a::Thing;\nfn f() { /* é */  }\n"
        );
        Ok(())
    }
}
