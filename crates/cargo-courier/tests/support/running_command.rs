//! The work that goes on while a command runs.

use std::io;
use std::process::Command;
use std::process::Output;
use std::thread;

/// Runs `command` to its end during `work`, and gives its output and the result of the work. The
/// error of the work has the output too.
pub(crate) fn output_during<T>(
    mut command: Command,
    work: impl FnOnce() -> io::Result<T>,
) -> io::Result<(Output, T)> {
    thread::scope(|scope| {
        let runner = scope.spawn(move || command.output());
        let result = work();
        let output = runner
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("the thread of the command stopped")))?;
        let result = result.map_err(|error| io::Error::other(format!("{error}: {output:?}")))?;
        Ok((output, result))
    })
}
