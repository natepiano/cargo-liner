//! `cargo mend` — opinionated visibility auditing for Rust crates and workspaces.
//!
//! Drives the compiler through `rustc_private` to resolve every path a crate
//! exposes, then reports items whose visibility is wider than their use
//! requires, along with the narrowing each one allows.

#![feature(rustc_private)]

extern crate rustc_driver;
extern crate rustc_hir;
extern crate rustc_interface;
extern crate rustc_middle;
extern crate rustc_session;
extern crate rustc_span;

mod compiler;
mod config;
mod constants;
mod fixes;
mod reporting;
mod rust_syntax;
mod rustc_identity;
mod selection;
mod toolchain_dispatch;

#[cfg(test)]
mod diagnostic_tests;
#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;

use std::env;
use std::io;
use std::io::IsTerminal;
use std::process::ExitCode;
use std::time::Duration;
use std::time::Instant;

use anyhow::Result;
use compiler::CompilerFixOutcome;
use compiler::DRIVER_ENV;
use config::BuildInfoMode;
use config::CompilerFixExecution;
use config::DiagnosticsConfig;
use config::FixApplication;
use config::OperationMode;
use config::WarningPolicy;
use constants::BUILD_INFO_UNKNOWN;
use constants::BUILD_RUSTC_COMMIT_HASH;
use constants::BUILD_RUSTC_HOST;
use constants::BUILD_RUSTC_RELEASE;
use fixes::MendRunner;
use reporting::BuildOutcome;
use reporting::CARGO_TERM_COLOR_ALWAYS;
use reporting::CARGO_TERM_COLOR_ENV;
use reporting::CARGO_TERM_COLOR_NEVER;
use reporting::CLICOLOR_DISABLED_VALUE;
use reporting::CLICOLOR_ENV;
use reporting::CLICOLOR_FORCE_ENV;
use reporting::ColorMode;
use reporting::CompilerStats;
use reporting::CompilerWarningFacts;
use reporting::DIAGNOSTICS_HELP_NAME_COLUMN_WIDTH;
use reporting::EXIT_CODE_ERROR;
use reporting::EXIT_CODE_WARNING;
use reporting::ExecutionOutcome;
use reporting::MendFailure;
use reporting::OutputFormat;
use reporting::PassEdits;
use reporting::Report;
use reporting::SubtreeReexportEdits;
use reporting::WarningPresence;
use selection::DisplayFilter;
use selection::Selection;

fn main() -> ExitCode {
    if env::var_os(DRIVER_ENV).is_some() {
        return compiler::driver_main();
    }

    if let Err(error) = toolchain_dispatch::dispatch() {
        eprintln!("mend: {error:#}");
        return ExitCode::from(EXIT_CODE_ERROR);
    }

    match run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("mend: {err}");
            MendFailure::exit_code()
        },
    }
}

fn build_diagnostics_help(diagnostics: &DiagnosticsConfig) -> String {
    let config_path = config::global_config_path()
        .map_or_else(|| "(unavailable)".to_string(), |p| p.display().to_string());

    let mut lines = vec![String::new(), "Diagnostics:".to_string()];
    for (code, enabled) in diagnostics.entries() {
        let name = code.as_str();
        let status = enabled.label();
        lines.push(format!(
            "  {name:<DIAGNOSTICS_HELP_NAME_COLUMN_WIDTH$} {status}"
        ));
    }
    lines.push(String::new());
    lines.push(format!("Config: {config_path}"));
    lines.join("\n")
}

fn build_info_text() -> String {
    let version = env!("CARGO_PKG_VERSION");
    let git_hash = option_env!("MEND_GIT_HASH").unwrap_or(BUILD_INFO_UNKNOWN);
    let build_id = option_env!("MEND_BUILD_ID").unwrap_or(BUILD_INFO_UNKNOWN);
    let build_sysroot = option_env!("MEND_BUILD_SYSROOT").unwrap_or(BUILD_INFO_UNKNOWN);
    format!(
        "cargo-mend {version}\n\
         git_hash: {git_hash}\n\
         build_id: {build_id}\n\
         build_sysroot: {build_sysroot}\n\
         build_rustc_release: {BUILD_RUSTC_RELEASE}\n\
         build_rustc_commit_hash: {BUILD_RUSTC_COMMIT_HASH}\n\
         build_rustc_host: {BUILD_RUSTC_HOST}"
    )
}

/// Sum of all fix-eligible items across the three categories.
const fn total_fixables(outcome: &ExecutionOutcome) -> usize {
    outcome.report.summary.fixable_with_fix
        + outcome.report.summary.fixable_with_fix_pub_use
        + outcome.compiler_fixable
}

/// Compiler fixes also clean unused imports created by a pub-use rewrite, even when not requested.
const fn compiler_fix_execution(
    requested: CompilerFixExecution,
    applied_pub_use: usize,
    warnings: CompilerWarningFacts,
) -> CompilerFixExecution {
    match requested {
        CompilerFixExecution::Run => CompilerFixExecution::Run,
        CompilerFixExecution::Skip => match warnings {
            CompilerWarningFacts::UnusedImportWarnings => {
                if applied_pub_use > 0 {
                    CompilerFixExecution::Run
                } else {
                    CompilerFixExecution::Skip
                }
            },
            CompilerWarningFacts::None => CompilerFixExecution::Skip,
        },
    }
}

fn run() -> Result<ExitCode, MendFailure> {
    let mut executable = compiler::RunningExecutable::open().map_err(MendFailure::Unexpected)?;
    let global = config::load_global_config();
    let after_help = build_diagnostics_help(&global.diagnostics);
    let cli = config::parse(&after_help);
    if cli.build_info == BuildInfoMode::Show {
        println!("{}", build_info_text());
        return Ok(ExitCode::SUCCESS);
    }
    compiler::RunWrapper::select_compiler()?;
    let selection = selection::resolve_cargo_selection(cli.cargo.explicit_manifest_path())
        .map_err(MendFailure::Unexpected)?;
    let cargo_plan = selection::build_cargo_check_plan(&selection, &cli.cargo);
    let loaded_config = config::load_config(
        selection.manifest_dir.as_path(),
        selection.workspace_root.as_path(),
        cli.manifest.config.as_deref(),
        &global,
    )
    .map_err(MendFailure::Unexpected)?;
    let operation_mode = OperationMode::from(&cli.fix);
    let color_mode = color_mode();
    let output_format = cli.output_format;
    let start = Instant::now();
    let wrapper =
        compiler::RunWrapper::resolve(cargo_plan.target_directory.as_path(), &mut executable)
            .map_err(MendFailure::Unexpected)?;
    let toolchain_probes = wrapper
        .toolchain_probes()
        .map_err(MendFailure::Unexpected)?;
    let mut runner = MendRunner::new(
        &selection,
        &cargo_plan,
        &loaded_config,
        color_mode,
        output_format,
        &toolchain_probes,
        wrapper,
    );
    let mut outcome = runner.run(operation_mode.clone())?;
    let mut accumulated_notice = outcome.notice.take();
    let mut accumulated_applied_pub_use = outcome.applied_pub_use;
    let mut accumulated_check_duration = outcome.check_duration;
    let mut total_compiler_fix_duration = Duration::ZERO;

    let mut passes = 1;

    match cli.fix.applies_fixes() {
        FixApplication::DoNotApply => {},
        FixApplication::Apply => loop {
            let fixed = run_compiler_fix(
                &mut runner,
                cli.fix.runs_compiler_fix(),
                &outcome,
                &operation_mode,
            )?;
            total_compiler_fix_duration += fixed.duration;

            if passes >= runner.fix_pass_limit() {
                break;
            }

            // A pass that wrote nothing leaves the tree it planned against, so
            // another pass would plan the same fix set and write nothing again.
            // Only a `cargo fix` run since then can change what mend finds.
            if outcome.pass_edits == PassEdits::Unchanged && fixed.edits == PassEdits::Unchanged {
                break;
            }

            // Re-scan applied mend fixes so visibility cascades converge without a
            // second invocation. Stop unless another pass strictly reduces the
            // remaining fixable set or wrote `pub_use_outside_subtree` edits: each
            // of those removes one link of a re-export chain and makes the next
            // link the finding, leaving the count level.
            let mut next = runner.run(operation_mode.clone())?;
            let next_total = total_fixables(&next);
            let prev_total = total_fixables(&outcome);
            accumulated_check_duration += next.check_duration;
            accumulated_applied_pub_use += next.applied_pub_use;
            if let Some(next_notice) = next.notice.take() {
                if let Some(notice) = accumulated_notice.as_mut() {
                    notice.merge(next_notice);
                } else {
                    accumulated_notice = Some(next_notice);
                }
            }
            outcome = next;
            match fix_pass_continuation(prev_total, next_total, outcome.subtree_reexport_edits) {
                FixPassContinuation::Continue => passes += 1,
                FixPassContinuation::Stop => break,
            }
        },
    }
    outcome.notice = accumulated_notice;
    outcome.applied_pub_use = accumulated_applied_pub_use;

    let total_duration = start.elapsed();
    let check_duration = accumulated_check_duration + total_compiler_fix_duration;

    // Apply display filter — narrows reported findings according to the
    // user's `--lib`, `--bin`, `--example`, `--test`, `--bench` flags.
    // Analysis already ran with `--all-targets`; the filter is purely a
    // display narrower.
    let display_filter = DisplayFilter::from_cli(&cli.cargo, &selection.packages);
    display_filter.apply(&mut outcome.report);

    render_outcome(
        &outcome,
        &selection,
        output_format,
        color_mode,
        total_duration,
        check_duration,
    )?;

    Ok(report_exit_code(&outcome.report, cli.warning_policy))
}

fn run_compiler_fix(
    runner: &mut MendRunner<'_>,
    requested: CompilerFixExecution,
    outcome: &ExecutionOutcome,
    operation_mode: &OperationMode,
) -> Result<CompilerFixOutcome, MendFailure> {
    match compiler_fix_execution(
        requested,
        outcome.applied_pub_use,
        outcome.compiler_warning_facts,
    ) {
        CompilerFixExecution::Run => {
            runner.fix_compiler(outcome.report.facts.all_features_coverage, operation_mode)
        },
        CompilerFixExecution::Skip => Ok(CompilerFixOutcome {
            duration: Duration::ZERO,
            edits:    PassEdits::Unchanged,
        }),
    }
}

fn report_exit_code(report: &Report, warning_policy: WarningPolicy) -> ExitCode {
    if report.outcome() == BuildOutcome::Failed {
        return ExitCode::from(EXIT_CODE_ERROR);
    }
    match (warning_policy, report.warning_presence()) {
        (WarningPolicy::Fail, WarningPresence::Present) => ExitCode::from(EXIT_CODE_WARNING),
        (WarningPolicy::Allow, WarningPresence::Present | WarningPresence::Absent)
        | (WarningPolicy::Fail, WarningPresence::Absent) => ExitCode::SUCCESS,
    }
}

/// Whether the convergence policy schedules another mend pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FixPassContinuation {
    Continue,
    Stop,
}

const fn fix_pass_continuation(
    previous_total: usize,
    next_total: usize,
    subtree_reexport_edits: SubtreeReexportEdits,
) -> FixPassContinuation {
    if next_total == 0 {
        return FixPassContinuation::Stop;
    }
    match subtree_reexport_edits {
        SubtreeReexportEdits::Written => FixPassContinuation::Continue,
        SubtreeReexportEdits::Unchanged => {
            if next_total < previous_total {
                FixPassContinuation::Continue
            } else {
                FixPassContinuation::Stop
            }
        },
    }
}

fn render_outcome(
    outcome: &ExecutionOutcome,
    selection: &Selection,
    output_format: OutputFormat,
    color_mode: ColorMode,
    total_duration: Duration,
    check_duration: Duration,
) -> Result<(), MendFailure> {
    let compiler_stats = CompilerStats {
        warnings: outcome.compiler_warnings,
        fixable:  outcome.compiler_fixable,
    };

    match output_format {
        OutputFormat::Json => {
            print!(
                "{}",
                reporting::render_report(&outcome.report, selection)
                    .map_err(MendFailure::Unexpected)?
            );
        },
        OutputFormat::Human => {
            print!(
                "{}",
                reporting::render_human_report(&outcome.report, &compiler_stats, color_mode)
            );
        },
    }

    if output_format == OutputFormat::Human {
        let mend_duration = total_duration.saturating_sub(check_duration);
        eprintln!(
            "{}",
            reporting::render_timing(total_duration, check_duration, mend_duration, color_mode)
        );
    }

    if let Some(notice) = outcome.notice.as_ref() {
        eprintln!("{}", notice.render_with_fixes(&selection.analysis_root));
    }

    Ok(())
}

fn color_mode() -> ColorMode {
    if let Ok(choice) = env::var(CLICOLOR_FORCE_ENV)
        && choice != CLICOLOR_DISABLED_VALUE
    {
        return ColorMode::Enabled;
    }

    if let Ok(choice) = env::var(CARGO_TERM_COLOR_ENV) {
        let color_mode = match choice.to_ascii_lowercase().as_str() {
            CARGO_TERM_COLOR_NEVER => Some(ColorMode::Disabled),
            CARGO_TERM_COLOR_ALWAYS => Some(ColorMode::Enabled),
            _ => None,
        };
        if let Some(color_mode) = color_mode {
            return color_mode;
        }
    }

    if let Ok(choice) = env::var(CLICOLOR_ENV)
        && choice == CLICOLOR_DISABLED_VALUE
    {
        return ColorMode::Disabled;
    }

    if io::stdout().is_terminal() || io::stderr().is_terminal() {
        return ColorMode::Enabled;
    }

    ColorMode::Disabled
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::ffi::OsString;

    use super::FixPassContinuation;
    use super::build_info_text;
    use super::color_mode;
    use super::compiler_fix_execution;
    use super::fix_pass_continuation;
    use crate::config::CompilerFixExecution;
    use crate::reporting::CARGO_TERM_COLOR_ALWAYS;
    use crate::reporting::CARGO_TERM_COLOR_ENV;
    use crate::reporting::CARGO_TERM_COLOR_NEVER;
    use crate::reporting::CLICOLOR_DISABLED_VALUE;
    use crate::reporting::CLICOLOR_ENV;
    use crate::reporting::CLICOLOR_FORCE_ENV;
    use crate::reporting::ColorMode;
    use crate::reporting::CompilerWarningFacts;
    use crate::reporting::SubtreeReexportEdits;

    #[test]
    fn subtree_reexport_edits_keep_convergence_running_until_no_fixables_remain() {
        for (previous_total, next_total, edits, expected) in [
            (
                2,
                1,
                SubtreeReexportEdits::Written,
                FixPassContinuation::Continue,
            ),
            (
                2,
                1,
                SubtreeReexportEdits::Unchanged,
                FixPassContinuation::Continue,
            ),
            (
                2,
                2,
                SubtreeReexportEdits::Written,
                FixPassContinuation::Continue,
            ),
            (
                2,
                2,
                SubtreeReexportEdits::Unchanged,
                FixPassContinuation::Stop,
            ),
            (
                2,
                3,
                SubtreeReexportEdits::Written,
                FixPassContinuation::Continue,
            ),
            (
                2,
                3,
                SubtreeReexportEdits::Unchanged,
                FixPassContinuation::Stop,
            ),
            (
                2,
                0,
                SubtreeReexportEdits::Written,
                FixPassContinuation::Stop,
            ),
            (
                2,
                0,
                SubtreeReexportEdits::Unchanged,
                FixPassContinuation::Stop,
            ),
        ] {
            assert_eq!(
                fix_pass_continuation(previous_total, next_total, edits),
                expected
            );
        }
    }

    /// Restores an environment variable to its previous value on drop.
    ///
    /// `env::set_var` and `env::remove_var` are unsafe in edition 2024 because a
    /// concurrent read from another thread is undefined behaviour. The suite runs
    /// under `cargo nextest`, which gives every test its own process, so nothing
    /// else observes these variables while a guard is alive.
    struct EnvGuard {
        key:      &'static str,
        previous: Option<OsString>,
    }

    #[allow(
        unsafe_code,
        reason = "std::env mutation is unsafe in edition 2024; see EnvGuard"
    )]
    impl EnvGuard {
        fn set(key: &'static str, value: &'static str) -> Self {
            let previous = env::var_os(key);
            // SAFETY: one test per process, so no concurrent reader. See EnvGuard.
            unsafe { env::set_var(key, value) };
            Self { key, previous }
        }

        fn remove(key: &'static str) -> Self {
            let previous = env::var_os(key);
            // SAFETY: one test per process, so no concurrent reader. See EnvGuard.
            unsafe { env::remove_var(key) };
            Self { key, previous }
        }
    }

    #[allow(
        unsafe_code,
        reason = "std::env mutation is unsafe in edition 2024; see EnvGuard"
    )]
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            if let Some(previous) = &self.previous {
                // SAFETY: one test per process, so no concurrent reader. See EnvGuard.
                unsafe { env::set_var(self.key, previous) };
            } else {
                // SAFETY: one test per process, so no concurrent reader. See EnvGuard.
                unsafe { env::remove_var(self.key) };
            }
        }
    }

    #[test]
    fn cargo_term_color_never_disables_color() {
        let _guard = EnvGuard::set(CARGO_TERM_COLOR_ENV, CARGO_TERM_COLOR_NEVER);
        assert!(matches!(color_mode(), ColorMode::Disabled));
    }

    #[test]
    fn cargo_term_color_always_enables_color() {
        let _guard = EnvGuard::set(CARGO_TERM_COLOR_ENV, CARGO_TERM_COLOR_ALWAYS);
        assert!(matches!(color_mode(), ColorMode::Enabled));
    }

    #[test]
    fn clicolor_zero_disables_color() {
        let _guard = EnvGuard::set(CLICOLOR_ENV, CLICOLOR_DISABLED_VALUE);
        let _cargo_term_color = EnvGuard::remove(CARGO_TERM_COLOR_ENV);
        assert!(matches!(color_mode(), ColorMode::Disabled));
    }

    #[test]
    fn term_does_not_enable_color_when_output_is_captured() {
        let _cargo_term_color = EnvGuard::remove(CARGO_TERM_COLOR_ENV);
        let _clicolor = EnvGuard::remove(CLICOLOR_ENV);
        let _clicolor_force = EnvGuard::remove(CLICOLOR_FORCE_ENV);
        let _term = EnvGuard::set("TERM", "xterm-256color");
        assert!(matches!(color_mode(), ColorMode::Disabled));
    }

    #[test]
    fn build_info_contains_expected_fields() {
        let build_info = build_info_text();

        assert!(build_info.starts_with(&format!("cargo-mend {}", env!("CARGO_PKG_VERSION"))));
        assert!(build_info.contains("\ngit_hash: "));
        assert!(build_info.contains("\nbuild_id: "));
        assert!(build_info.contains("\nbuild_sysroot: "));
    }
    #[test]
    fn compiler_fix_execution_preserves_requested_and_self_healing_triggers() {
        for (applied, warnings, expected) in [
            (0, CompilerWarningFacts::None, CompilerFixExecution::Skip),
            (1, CompilerWarningFacts::None, CompilerFixExecution::Skip),
            (
                0,
                CompilerWarningFacts::UnusedImportWarnings,
                CompilerFixExecution::Skip,
            ),
            (
                1,
                CompilerWarningFacts::UnusedImportWarnings,
                CompilerFixExecution::Run,
            ),
        ] {
            assert_eq!(
                compiler_fix_execution(CompilerFixExecution::Run, applied, warnings),
                CompilerFixExecution::Run
            );
            assert_eq!(
                compiler_fix_execution(CompilerFixExecution::Skip, applied, warnings),
                expected
            );
        }
    }
}
