use std::fmt::Display;
use std::io;
use std::io::Error;
use std::io::Write;
use std::process::ExitCode;

use crate::outcome::Outcome;

pub(crate) fn error(text: impl Display) { let _ = line_to(&mut io::stderr().lock(), text); }

pub(crate) fn write(text: impl Display) -> io::Result<()> {
    line_to(&mut io::stdout().lock(), text)
}

fn line_to(out: &mut impl Write, text: impl Display) -> io::Result<()> {
    writeln!(out, "{text}")?;
    out.flush()
}

pub(super) fn information(text: impl Display) -> ExitCode {
    if let Err(reason) = write(text) {
        write_error("program information", &reason);
        return Outcome::Failed.exit();
    }
    ExitCode::SUCCESS
}

fn write_error(result: &str, reason: &Error) {
    error(format_args!("{result}. Cannot write the result: {reason}"));
}

pub(super) fn report(outcome: Outcome, detail: impl Display) -> ExitCode {
    report_to(&mut io::stdout().lock(), outcome, detail)
}

fn report_to(out: &mut impl Write, outcome: Outcome, detail: impl Display) -> ExitCode {
    let line = outcome.line(detail);
    if let Err(reason) = line_to(out, &line) {
        write_error(&line, &reason);
    }
    outcome.exit()
}

#[cfg(test)]
mod tests {
    use std::process::ExitCode;

    use super::report_to;
    use crate::outcome::Outcome;

    #[test]
    fn an_output_error_preserves_the_store_result() {
        for (outcome, status) in [
            (Outcome::Saved, 0),
            (Outcome::Refused, 2),
            (Outcome::Failed, 1),
        ] {
            assert_eq!(
                report_to(&mut Vec::new(), outcome, "detail"),
                ExitCode::from(status)
            );
            let mut full: &mut [u8] = &mut [];
            assert_eq!(
                report_to(&mut full, outcome, "detail"),
                ExitCode::from(status)
            );
        }
    }
}
