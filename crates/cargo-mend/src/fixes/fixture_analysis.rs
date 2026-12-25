use std::collections::BTreeSet;
use std::path::Path;

use anyhow::Result;

use super::imports;
use super::imports_at_top;
use super::inline_path_qualified_type;
use super::prefer_module_import;
use crate::reporting::Finding;
use crate::rust_syntax::ParsedSources;
use crate::selection::CARGO_TARGET_KIND_LIB;
use crate::selection::PackageMetadata;
use crate::selection::Selection;
use crate::selection::SelectionScope;
use crate::selection::TargetMetadata;
use crate::selection::TargetSupport;

/// Run the real syntax scans after a fixture's compiler analysis.
pub(crate) fn collect_fixture_syntax_findings(selection: &Selection) -> Result<Vec<Finding>> {
    let sources = ParsedSources::for_selection(selection);
    let mut findings = imports::scan_selection(selection, &sources)?.findings;
    findings.extend(prefer_module_import::scan_selection(selection, &sources)?.findings);
    findings.extend(inline_path_qualified_type::scan_selection(selection, &sources)?.findings);
    findings.extend(imports_at_top::scan_selection(selection, &sources)?.findings);
    Ok(findings)
}

/// A `Selection` of one package at `root`, with one library target for each crate root.
/// Each path in `crate_roots` is relative to `root`.
pub(super) fn fixture_selection(root: &Path, crate_roots: &[&str]) -> Selection {
    Selection {
        manifest_path:    root.join("Cargo.toml"),
        manifest_dir:     root.to_path_buf(),
        workspace_root:   root.to_path_buf(),
        target_directory: root.join("target"),
        analysis_root:    root.to_path_buf(),
        scope:            SelectionScope::SinglePackage,
        package_roots:    vec![root.to_path_buf()],
        packages:         vec![PackageMetadata {
            id:               "syntax_fixture".to_string(),
            manifest_path:    root.join("Cargo.toml"),
            root:             root.to_path_buf(),
            dependency_names: BTreeSet::new(),
            targets:          crate_roots
                .iter()
                .map(|crate_root| TargetMetadata {
                    kind:              vec![CARGO_TARGET_KIND_LIB.to_string()],
                    crate_types:       vec![CARGO_TARGET_KIND_LIB.to_string()],
                    name:              (*crate_root).to_string(),
                    src_path:          root.join(crate_root),
                    edition:           "2024".to_string(),
                    required_features: Vec::new(),
                    doc:               TargetSupport::Enabled,
                    doctest:           TargetSupport::Enabled,
                    test:              TargetSupport::Enabled,
                })
                .collect(),
        }],
    }
}

mod tests {
    use std::collections::BTreeSet;
    use std::fs;

    use anyhow::Result;
    use tempfile::tempdir;

    use super::collect_fixture_syntax_findings;
    use super::fixture_selection;
    use crate::config::DiagnosticCode;
    use crate::support;

    /// Has one case for each of the four import scans.
    const SHARED_SOURCE: &str = "use crate::area::helper::Item;
use crate::tools::run;

fn shared(_: Item, _: std::time::Duration) {
    use crate::tools::Kind;
    run();
    let _: Kind = Kind;
}
";

    #[test]
    fn included_file_has_no_import_findings() -> Result<()> {
        let all_scans = BTreeSet::from([
            DiagnosticCode::ShortenLocalCrateImport,
            DiagnosticCode::PreferModuleImport,
            DiagnosticCode::InlinePathQualifiedType,
            DiagnosticCode::ImportsAtTop,
        ]);
        for (area_mount, second_library, expected_codes) in [
            ("mod shared;\n", "", all_scans),
            ("include!(\"area/shared.rs\");\n", "", BTreeSet::new()),
            // The first package is scanned before the package that has the include.
            (
                "",
                "include!(\"../../first/src/area/shared.rs\");\n",
                BTreeSet::new(),
            ),
        ] {
            let temp = tempdir()?;
            let root = fs::canonicalize(temp.path())?;
            let area = format!("mod helper;\n{area_mount}");
            support::write_fixture_files(
                &root,
                &[
                    ("first/src/lib.rs", "mod area;\nmod tools;\n"),
                    (
                        "first/src/tools.rs",
                        "pub(crate) struct Kind;\npub(crate) fn run() {}\n",
                    ),
                    ("first/src/area.rs", area.as_str()),
                    ("first/src/area/helper.rs", "pub(super) struct Item;\n"),
                    ("first/src/area/shared.rs", SHARED_SOURCE),
                    ("second/src/lib.rs", second_library),
                ],
            )?;
            let mut selection = fixture_selection(&root.join("first"), &["src/lib.rs"]);
            let second = fixture_selection(&root.join("second"), &["src/lib.rs"]);
            selection.package_roots.extend(second.package_roots);
            selection.packages.extend(second.packages);

            let codes = collect_fixture_syntax_findings(&selection)?
                .iter()
                .map(|finding| finding.diagnostic_code)
                .collect::<BTreeSet<_>>();
            assert_eq!(codes, expected_codes, "{area_mount}{second_library}");
        }
        Ok(())
    }
}
