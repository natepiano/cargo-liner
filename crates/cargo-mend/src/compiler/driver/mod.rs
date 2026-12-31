use std::env;
use std::ffi::OsString;
use std::iter;
use std::process::Command;
use std::process::ExitCode;
use std::process::Stdio;
use std::time::Instant;

use anyhow::Context;
use anyhow::Error;
use anyhow::Result;
use anyhow::bail;
use rustc_driver::Callbacks;
use rustc_driver::Compilation;
use rustc_interface::interface::Compiler;
use rustc_middle::ty::TyCtxt;
use rustc_span::def_id::LOCAL_CRATE;

use super::analyzing::AnalyzingMarker;
use super::constants::CARGO_PRIMARY_PACKAGE_ENV;
use super::constants::PASSTHROUGH_RUSTC_WRAPPER_ENV;
use super::settings::DriverSettings;
use super::sweep_counters;
use super::toolchain_probes;
use super::toolchain_probes::ProbeInvocation;
use super::visibility;
use super::visibility::FindingsPersistence;
use crate::reporting::EXIT_CODE_ERROR;
use crate::rustc_identity::RUSTC_BIN;

#[cfg(test)]
mod fixture;

#[cfg(test)]
pub(crate) use fixture::analyze_fixture_json;
#[cfg(test)]
pub(crate) use fixture::read_fixture_selection;

#[derive(Debug)]
struct AnalysisCallbacks {
    driver_settings: DriverSettings,
    error:           Option<Error>,
}

impl AnalysisCallbacks {
    const fn new(driver_settings: DriverSettings) -> Self {
        Self {
            driver_settings,
            error: None,
        }
    }
}

impl Callbacks for AnalysisCallbacks {
    fn after_analysis(&mut self, _: &Compiler, ty_ctxt: TyCtxt<'_>) -> Compilation {
        let crate_name = ty_ctxt.crate_name(LOCAL_CRATE);
        let _analyzing_marker =
            AnalyzingMarker::new(&self.driver_settings.analyzing_dir, crate_name.as_str());
        let analysis_start = Instant::now();
        let findings = visibility::collect_and_store_findings(ty_ctxt, &self.driver_settings);
        sweep_counters::report(crate_name.as_str(), analysis_start.elapsed());
        match findings {
            Ok(FindingsPersistence::OutsideAnalysisScope | FindingsPersistence::ReportWritten) => {
                Compilation::Continue
            },
            Err(err) => {
                self.error = Some(err);
                Compilation::Stop
            },
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct PassthroughInvocation {
    program: OsString,
    args:    Vec<OsString>,
}

impl PassthroughInvocation {
    fn new(wrapper_args: &[OsString], rustc_wrapper: Option<OsString>) -> Result<Self> {
        let rustc = wrapper_args
            .get(1)
            .context("compiler driver expected rustc path in wrapper arguments")?;
        let rustc_args = wrapper_args.iter().skip(2).cloned();

        let passthrough_invocation = match rustc_wrapper {
            Some(program) => Self {
                program,
                args: iter::once(rustc.clone()).chain(rustc_args).collect(),
            },
            None => Self {
                program: rustc.clone(),
                args:    rustc_args.collect(),
            },
        };
        Ok(passthrough_invocation)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args);
        command
    }
}

/// Compatibility trait for `rustc_driver::catch_with_exit_code` which returns
/// `i32` on stable 1.94 and `ExitCode` from 1.95+ (PR #150379).
trait IntoExitCode {
    fn into_exit_code(self) -> ExitCode;
}

impl IntoExitCode for i32 {
    fn into_exit_code(self) -> ExitCode {
        ExitCode::from(u8::try_from(self).unwrap_or(EXIT_CODE_ERROR))
    }
}

impl IntoExitCode for ExitCode {
    fn into_exit_code(self) -> ExitCode { self }
}

pub(crate) fn driver_main() -> ExitCode {
    match driver_main_impl() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("mend: {err:#}");
            ExitCode::from(EXIT_CODE_ERROR)
        },
    }
}

fn driver_main_impl() -> Result<ExitCode> {
    let wrapper_args: Vec<OsString> = env::args_os().collect();
    if wrapper_args.len() < 2 {
        bail!("compiler driver expected rustc wrapper arguments");
    }
    if passthrough_rustc_wrapper().is_none()
        && let ProbeInvocation::Query(code) = toolchain_probes::run_query(&wrapper_args)?
    {
        return Ok(code);
    }
    let Ok(driver_settings) = DriverSettings::from_env() else {
        return passthrough_to_rustc(&wrapper_args);
    };
    // Cargo sets the variable named by `CARGO_PRIMARY_PACKAGE_ENV` only on units
    // belonging to a selected package, so its absence marks an unrequested workspace member.
    // `passthrough_to_rustc` compiles those through the ambient wrapper named by
    // `PASSTHROUGH_RUSTC_WRAPPER_ENV`, or bare `rustc` when none is set.
    // Requiring that wrapper before honoring the variable tied the analyzed
    // crate set to whether a caching wrapper happened to be installed.
    if env::var_os(CARGO_PRIMARY_PACKAGE_ENV).is_none() {
        return passthrough_to_rustc(&wrapper_args);
    }

    let rustc_args: Vec<String> = iter::once(RUSTC_BIN.to_string())
        .chain(
            wrapper_args
                .into_iter()
                .skip(2)
                .map(|arg| arg.to_string_lossy().into_owned()),
        )
        .collect();

    let mut analysis_callbacks = AnalysisCallbacks::new(driver_settings);
    let compiler_exit_code = rustc_driver::catch_with_exit_code(|| {
        rustc_driver::run_compiler(&rustc_args, &mut analysis_callbacks);
    })
    .into_exit_code();

    let exit_code = analysis_callbacks.error.map_or(compiler_exit_code, |err| {
        eprintln!("mend: {err:#}");
        ExitCode::FAILURE
    });

    Ok(exit_code)
}

fn passthrough_to_rustc(wrapper_args: &[OsString]) -> Result<ExitCode> {
    let passthrough_invocation =
        PassthroughInvocation::new(wrapper_args, passthrough_rustc_wrapper())?;
    let exit_status = passthrough_invocation
        .command()
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .context("failed to invoke rustc passthrough from mend wrapper")?;
    Ok(exit_code_from_i32(
        exit_status
            .code()
            .unwrap_or_else(|| i32::from(EXIT_CODE_ERROR)),
    ))
}

fn passthrough_rustc_wrapper() -> Option<OsString> {
    env::var_os(PASSTHROUGH_RUSTC_WRAPPER_ENV).filter(|value| !value.is_empty())
}

fn exit_code_from_i32(code: i32) -> ExitCode {
    let normalized_code = u8::try_from(code).unwrap_or(EXIT_CODE_ERROR);
    ExitCode::from(normalized_code)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use anyhow::Result;

    use super::PassthroughInvocation;

    #[test]
    fn passthrough_invocation_uses_rustc_without_existing_wrapper() -> Result<()> {
        let wrapper_args = wrapper_args();

        let passthrough_invocation = PassthroughInvocation::new(&wrapper_args, None)?;

        assert_eq!(
            passthrough_invocation,
            PassthroughInvocation {
                program: OsString::from("/toolchain/bin/rustc"),
                args:    vec![OsString::from("-vV")],
            }
        );
        Ok(())
    }

    #[test]
    fn passthrough_invocation_chains_existing_wrapper_before_rustc() -> Result<()> {
        let wrapper_args = wrapper_args();

        let passthrough_invocation =
            PassthroughInvocation::new(&wrapper_args, Some(OsString::from("/cache/kache")))?;

        assert_eq!(
            passthrough_invocation,
            PassthroughInvocation {
                program: OsString::from("/cache/kache"),
                args:    vec![
                    OsString::from("/toolchain/bin/rustc"),
                    OsString::from("-vV")
                ],
            }
        );
        Ok(())
    }

    fn wrapper_args() -> Vec<OsString> {
        vec![
            OsString::from("/target/debug/cargo-mend"),
            OsString::from("/toolchain/bin/rustc"),
            OsString::from("-vV"),
        ]
    }
}
