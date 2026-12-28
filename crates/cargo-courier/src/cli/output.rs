//! What each command prints: its report, a text, an error and the faults of the settings.

use std::fmt::Display;
use std::io;
use std::io::Write;
use std::process::ExitCode;

use anyhow::Error;

use crate::config::Settings;
use crate::constants;
use crate::constants::FAILURE_STATUS;
use crate::constants::HomeError;
use crate::constants::PROGRAM;
use crate::outcome::Report;
use crate::send::failure_alert;

/// Prints the report to stdout and gives its exit code.
pub(crate) fn print(report: &Report) -> ExitCode { print_to(report, &mut io::stdout().lock()) }

/// Prints one text to stderr. A write that fails has no effect, because no other stream can show
/// the text.
pub(crate) fn print_error(text: impl Display) { let _ = writeln!(io::stderr().lock(), "{text}"); }

/// Prints an error of `command` with all its causes to stderr.
pub(crate) fn print_command_error(command: &str, error: impl Into<Error>) {
    let error: Error = error.into();
    print_error(format_args!("{PROGRAM} {command}: {error:#}"));
}

/// Loads the settings and prints each fault in them to stderr.
pub(crate) fn load_settings() -> Result<Settings, HomeError> {
    let settings = Settings::load(&constants::settings_directory()?);
    for fault in settings.faults() {
        print_error(format_args!("{PROGRAM}: {fault}"));
    }
    if settings.waits.faults().next().is_none()
        && let Err(error) = constants::state_root()
            .map_err(Error::from)
            .and_then(|root| failure_alert::clear_wait_mark(&root).map_err(Error::from))
    {
        print_error(format_args!("{PROGRAM}: {error:#}"));
    }
    Ok(settings)
}

/// Gives the exit code of the outcome only when the caller can read the result.
fn print_to(report: &Report, out: &mut impl Write) -> ExitCode {
    match report.write(out) {
        Ok(()) => report.exit_code(),
        Err(error) => {
            print_error(format_args!("{PROGRAM}: write the result: {error}"));
            report.unwritten_exit_code()
        },
    }
}

/// Prints the text of a command that has no outcome.
pub(crate) fn print_text(text: impl Display) -> ExitCode {
    match writeln!(io::stdout().lock(), "{text}") {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            print_error(format_args!("{PROGRAM}: write the text: {error}"));
            ExitCode::from(FAILURE_STATUS)
        },
    }
}

#[cfg(test)]
mod tests {
    use std::process::ExitCode;

    use super::Report;
    use crate::outcome::Outcome;

    #[test]
    fn a_result_that_cannot_be_written_is_unknown_without_a_proven_failure() {
        let pending = exit_code(Outcome::Pending);
        for (outcome, unwritten) in [
            (Outcome::Sent, pending),
            (Outcome::Kept, pending),
            (Outcome::Held, pending),
            (Outcome::Pending, pending),
            (Outcome::Refused, exit_code(Outcome::Refused)),
            (Outcome::Failed, exit_code(Outcome::Failed)),
        ] {
            let report = Report::new(outcome, "detail".to_owned());
            assert_eq!(
                super::print_to(&report, &mut Vec::new()),
                exit_code(outcome)
            );
            // An empty slice has no space for a byte.
            let mut full: &mut [u8] = &mut [];
            assert_eq!(
                super::print_to(&report, &mut full),
                unwritten,
                "{outcome:?}"
            );
        }
    }

    fn exit_code(outcome: Outcome) -> ExitCode { Report::new(outcome, String::new()).exit_code() }
}
