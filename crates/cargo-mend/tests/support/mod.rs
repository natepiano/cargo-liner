#![allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
#![allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
#![allow(clippy::panic, reason = "tests should panic on unexpected values")]
#![allow(
    clippy::needless_raw_string_hashes,
    reason = "test fixtures use raw strings with varying hash counts for readability"
)]

mod diagnostics;
mod mend_json;
mod report;

pub(super) use std::collections::BTreeSet;
use std::ffi::OsStr;
pub(super) use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

use anyhow::Context;
use anyhow::Result;
pub(super) use tempfile::tempdir;
use walkdir::DirEntry;
use walkdir::WalkDir;

pub(super) use self::diagnostics::AdvertisedFix;
pub(super) use self::diagnostics::DiagnosticBatch;
pub(super) use self::diagnostics::DiagnosticCode;
pub(super) use self::diagnostics::FixSummaryBucket;
pub(super) use self::diagnostics::FixSupport;
pub(super) use self::diagnostics::assert_codes_at;
pub(super) use self::diagnostics::diagnostic_spec;
pub(super) use self::diagnostics::findings_at;
pub(super) use self::diagnostics::member_report;
pub(super) use self::diagnostics::single_compile_target;
pub(super) use self::mend_json::CargoDirectories;
pub(super) use self::mend_json::fix_support_for;
pub(super) use self::mend_json::mend_command;
pub(super) use self::mend_json::parse_mend_json_output;
pub(super) use self::mend_json::report_from_mend_output;
pub(super) use self::report::ExpectedFinding;
pub(super) use self::report::Finding;
pub(super) use self::report::Report;

/// Permit the `pub(crate) mod` that the module import fixtures use.
pub(super) const MODULE_IMPORT_FIXTURE_CONFIG: &str =
    "[diagnostics]\nreview_pub_mod = false\n\n[visibility]\npub_in_path = \"permitted\"\n";

/// Mirrors `src/config/pub_in_path.rs`. Fixtures pin the setting explicitly
/// because project `mend.toml` beats the machine-global config: a fixture that
/// writes none inherits whatever the developer configured, so its result would
/// depend on who runs the suite.
#[derive(Clone, Copy)]
pub(super) enum PubInPath {
    Permitted,
    Required,
}

impl PubInPath {
    pub(super) const fn config_value(self) -> &'static str {
        match self {
            Self::Permitted => "permitted",
            Self::Required => "required",
        }
    }
}

/// Writes each `(path, text)` of `files` below `root`.
pub(super) fn write_fixture_files(root: &Path, files: &[(&str, &str)]) -> Result<()> {
    for (relative_path, text) in files {
        let path = root.join(relative_path);
        fs::create_dir_all(path.parent().context("fixture file has no parent")?)?;
        fs::write(path, text)?;
    }
    Ok(())
}

/// Writes the fixture's `mend.toml` pinning `pub_in_path`. A fixture that needs
/// more `mend.toml` content writes its own file afterwards and must carry the
/// pin in that literal.
pub(super) fn pin_pub_in_path(project_root: &Path, pub_in_path: PubInPath) {
    fs::write(
        project_root.join("mend.toml"),
        format!(
            "[visibility]\npub_in_path = \"{}\"\n",
            pub_in_path.config_value()
        ),
    )
    .expect("write fixture mend.toml");
}

/// Turns `pub_use_outside_subtree` off in a fixture whose sideways re-export
/// exists to exercise a different diagnostic. Call after `pin_pub_in_path`.
pub(super) fn allow_pub_use_outside_subtree(project_root: &Path) {
    let config_path = project_root.join("mend.toml");
    let existing = fs::read_to_string(&config_path).unwrap_or_default();
    fs::write(
        config_path,
        format!("[diagnostics]\npub_use_outside_subtree = false\n\n{existing}"),
    )
    .expect("write fixture mend.toml");
}

/// Runs mend on `manifest_path` from the fixture's own directory, the way a
/// user runs it in a project: `cargo fix`, which `--fix-compiler`, `--fix-all`
/// and the unused-import cleanup run, looks for version control from its
/// working directory.
pub(super) fn mend_command_for(manifest_path: &Path) -> Command {
    let mut command = mend_command();
    command.arg("--manifest-path").arg(manifest_path);
    if let Some(fixture_root) = manifest_path.parent() {
        command.current_dir(fixture_root);
    }
    command
}

/// Makes a fixture a git repository. `cargo fix`, which `--fix-compiler`,
/// `--fix-all` and the unused-import cleanup chain, refuses to edit a package
/// that is not under version control. An empty repository is enough — mend
/// already passes `--allow-dirty` and `--allow-staged`.
pub(super) fn init_git_repo(project_root: &Path) {
    let status = Command::new("git")
        .arg("init")
        .arg("--quiet")
        .arg(project_root)
        .status()
        .expect("run git init");
    assert!(status.success(), "git init failed for the fixture");
}

/// The suffix mend uses for a stored findings report.
pub(super) const STORED_REPORT_SUFFIX: &str = ".mend.json";

/// Require at least one report in the fixture's Cargo build directory.
/// Mend writes each report beside its unit's `.rmeta` file.
/// Cargo's artifact message names that metadata file so mend can find the report.
pub(super) fn stored_report_paths(project_root: &Path) -> Vec<PathBuf> {
    let directories = CargoDirectories::for_fixture(project_root);
    let paths: Vec<_> = WalkDir::new(directories.build_directory)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .map(DirEntry::into_path)
        .filter(|path| {
            path.file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|file_name| file_name.ends_with(STORED_REPORT_SUFFIX))
        })
        .collect();
    assert!(
        !paths.is_empty(),
        "missing stored findings report for {}",
        project_root.display()
    );
    paths
}

pub(super) fn assert_summary_matches_findings(report: &Report) {
    mend_json::assert_summary_matches_findings(report);
}

pub(super) fn cargo_command() -> Command { mend_json::cargo_command() }

pub(super) fn expected_summary_from_findings(
    expected_findings: &[ExpectedFinding],
) -> self::report::Summary {
    mend_json::expected_summary_from_findings(expected_findings)
}

pub(super) fn expected_summary_text(report: &Report) -> String {
    mend_json::expected_summary_text(report)
}

pub(super) fn run_mend_json(manifest_path: &Path) -> Report {
    mend_json::run_mend_json(manifest_path)
}

pub(super) fn strip_ansi(input: &str) -> String { mend_json::strip_ansi(input) }
