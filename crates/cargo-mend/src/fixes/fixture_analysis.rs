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
    use crate::selection::Selection;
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

    /// Has one case for each of the three scans that add a name.
    const INCLUDING_SOURCE: &str = "use crate::tools::run;

fn including(_: std::time::Duration) {
    use crate::tools::Kind;
    run();
    let _: Kind = Kind;
}
";
    const REPEATED_ITEMS: &str = "struct Duration;\nstruct Kind;\nmod tools {}\n";

    const INCLUDE: &str = "include!(\"area/text.rs\");\n";
    const MANIFEST_INCLUDE: &str =
        "include!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/src/area/text.rs\"));\n";
    const MANIFEST_SHARED_INCLUDE: &str =
        "include!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/src/area/shared.rs\"));\n";
    const UNRELATED_ITEM: &str = "const OTHER: u8 = 0;\n";

    fn diagnostic_codes(selection: &Selection) -> Result<BTreeSet<DiagnosticCode>> {
        Ok(collect_fixture_syntax_findings(selection)?
            .iter()
            .map(|finding| finding.diagnostic_code)
            .collect())
    }

    /// The codes for `area`, a file whose `INCLUDE` adds `included_text`.
    fn including_file_codes(area: &str, included_text: &str) -> Result<BTreeSet<DiagnosticCode>> {
        let temp = tempdir()?;
        let root = fs::canonicalize(temp.path())?;
        support::write_fixture_files(
            &root,
            &[
                ("src/lib.rs", "mod area;\nmod tools;\n"),
                (
                    "src/tools.rs",
                    "pub(crate) trait Apply {}\npub(crate) struct Kind;\npub(crate) struct Other;\n\
                     pub(crate) struct r#type;\npub(crate) fn run() {}\n",
                ),
                ("src/area.rs", area),
                ("src/area/text.rs", included_text),
                ("src/area/nested.rs", REPEATED_ITEMS),
            ],
        )?;
        diagnostic_codes(&fixture_selection(&root, &["src/lib.rs"]))
    }

    /// Each new `use` line repeated a name of the included text (E0252 or E0255).
    #[test]
    fn names_of_an_included_text_get_no_import_findings() -> Result<()> {
        let all_scans = BTreeSet::from([
            DiagnosticCode::PreferModuleImport,
            DiagnosticCode::InlinePathQualifiedType,
            DiagnosticCode::ImportsAtTop,
        ]);
        for (mount, included_text, expected_codes) in [
            (INCLUDE, UNRELATED_ITEM, all_scans.clone()),
            (
                INCLUDE,
                "struct Duration;\n",
                BTreeSet::from([
                    DiagnosticCode::PreferModuleImport,
                    DiagnosticCode::ImportsAtTop,
                ]),
            ),
            (INCLUDE, REPEATED_ITEMS, BTreeSet::new()),
            (
                INCLUDE,
                "use crate::other::{Kind, tools};\nuse std::time::Duration;\n",
                BTreeSet::new(),
            ),
            // The rewrite removed the `run` import that the included text uses (E0425).
            (
                INCLUDE,
                "fn included() { run(); }\n",
                BTreeSet::from([
                    DiagnosticCode::InlinePathQualifiedType,
                    DiagnosticCode::ImportsAtTop,
                ]),
            ),
            (INCLUDE, "include!(\"nested.rs\");\n", BTreeSet::new()),
            ("include!(\"absent.rs\");\n", "", BTreeSet::new()),
            // The manifest directory is known, so only the names of the text count.
            (MANIFEST_INCLUDE, UNRELATED_ITEM, all_scans.clone()),
            (MANIFEST_INCLUDE, REPEATED_ITEMS, BTreeSet::new()),
            (
                "include!(concat!(\"area/\", \"text.rs\"));\n",
                "",
                BTreeSet::new(),
            ),
            (
                "mod inner { include!(concat!(\"area/\", \"text.rs\")); }\n",
                "",
                all_scans,
            ),
        ] {
            let codes = including_file_codes(&format!("{INCLUDING_SOURCE}{mount}"), included_text)?;
            assert_eq!(codes, expected_codes, "{mount}{included_text}");
        }
        Ok(())
    }

    #[test]
    fn names_of_an_included_text_block_only_new_bindings() -> Result<()> {
        let inline_call = "fn including() { crate::tools::run(); }\n";
        let two_scopes = "use crate::tools::run;\nfn including() { run(); }\n\
                          mod inner {\n    use crate::tools::run;\n    fn nested() { run(); }\n}\n";
        let raw_name = "fn including() {\n    use crate::tools::r#type;\n    let _ = r#type;\n}\n";
        for (including_source, included_text, expected_codes) in [
            (
                inline_call,
                UNRELATED_ITEM,
                BTreeSet::from([DiagnosticCode::PreferModuleImport]),
            ),
            (inline_call, "mod tools {}\n", BTreeSet::new()),
            (
                two_scopes,
                UNRELATED_ITEM,
                BTreeSet::from([DiagnosticCode::PreferModuleImport]),
            ),
            // The included text has the name `tools`, so only `inner` can import the module.
            (
                two_scopes,
                "fn included() { crate::tools::other(); }\n",
                BTreeSet::from([DiagnosticCode::PreferModuleImport]),
            ),
            (
                raw_name,
                UNRELATED_ITEM,
                BTreeSet::from([DiagnosticCode::ImportsAtTop]),
            ),
            (raw_name, "struct r#type;\n", BTreeSet::new()),
            // An `as _` import binds no name.
            (
                "fn including() {\n    use crate::tools::Apply as _;\n}\n",
                "fn included(_: u8) {}\n",
                BTreeSet::from([DiagnosticCode::ImportsAtTop]),
            ),
            // The module already binds `Kind`.
            (
                "use crate::tools::Kind;\nfn including(_: Kind) {\n    use crate::tools::{Kind, Other};\n    let _: (Kind, Other);\n}\n",
                "fn included(_: Kind) {}\n",
                BTreeSet::from([DiagnosticCode::ImportsAtTop]),
            ),
        ] {
            let codes =
                including_file_codes(&format!("{including_source}{INCLUDE}"), included_text)?;
            assert_eq!(codes, expected_codes, "{including_source}{included_text}");
        }
        Ok(())
    }

    #[test]
    fn included_file_has_no_import_findings() -> Result<()> {
        let all_scans = BTreeSet::from([
            DiagnosticCode::ShortenLocalCrateImport,
            DiagnosticCode::PreferModuleImport,
            DiagnosticCode::InlinePathQualifiedType,
            DiagnosticCode::ImportsAtTop,
        ]);
        for (area_mount, second_library, expected_codes) in [
            ("mod shared;\n", "", all_scans.clone()),
            ("include!(\"area/shared.rs\");\n", "", BTreeSet::new()),
            // The first package is scanned before the package that has the include.
            (
                "",
                "include!(\"../../first/src/area/shared.rs\");\n",
                BTreeSet::new(),
            ),
            (MANIFEST_SHARED_INCLUDE, "", BTreeSet::new()),
            // Only the second package compiles `outside.rs`, so its path is in that package.
            (
                "mod shared;\n",
                "#[path = \"../../first/outside.rs\"]\nmod outside;\n",
                all_scans,
            ),
        ] {
            let temp = tempdir()?;
            let root = fs::canonicalize(temp.path())?;
            let area = format!("mod helper;\n{area_mount}");
            support::write_fixture_files(
                &root,
                &[
                    ("first/Cargo.toml", ""),
                    ("first/src/lib.rs", "mod area;\nmod tools;\n"),
                    (
                        "first/src/tools.rs",
                        "pub(crate) struct Kind;\npub(crate) fn run() {}\n",
                    ),
                    ("first/src/area.rs", area.as_str()),
                    ("first/src/area/helper.rs", "pub(super) struct Item;\n"),
                    ("first/src/area/shared.rs", SHARED_SOURCE),
                    ("first/outside.rs", MANIFEST_SHARED_INCLUDE),
                    ("second/Cargo.toml", ""),
                    ("second/src/lib.rs", second_library),
                ],
            )?;
            let mut selection = fixture_selection(&root.join("first"), &["src/lib.rs"]);
            let second = fixture_selection(&root.join("second"), &["src/lib.rs"]);
            selection.package_roots.extend(second.package_roots);
            selection.packages.extend(second.packages);

            assert_eq!(
                diagnostic_codes(&selection)?,
                expected_codes,
                "{area_mount}{second_library}"
            );
        }
        Ok(())
    }
}
