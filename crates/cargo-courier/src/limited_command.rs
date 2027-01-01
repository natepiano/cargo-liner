//! Run a command with closed input and output streams.

use std::io;
use std::process::Child;
use std::process::Command;
use std::process::Stdio;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use crate::outcome;
use crate::outcome::Problem;

pub(crate) enum Completion {
    Success,
    Failed(Problem),
    TimedOut(Problem),
}

pub(crate) fn start(command: &mut Command) -> io::Result<Child> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| outcome::failed("start command", error))
}

pub(crate) fn run(command: &mut Command, limit: Duration) -> Completion {
    let mut child = match start(command) {
        Ok(child) => child,
        Err(error) => return Completion::Failed(error.into()),
    };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Completion::Success;
                }
                let error = io::Error::other(format!("command ended with {status}"));
                return Completion::Failed(error.into());
            },
            Ok(None) if start.elapsed() < limit => {
                thread::sleep(Duration::from_millis(10));
            },
            result => {
                let stopped = child.kill();
                let collected = child.wait();
                if let Err(error) = result {
                    return Completion::Failed(outcome::failed("check command", error).into());
                }
                // The command can finish its work before the timeout.
                let error = if let Err(error) = collected {
                    outcome::failed("collect command", error)
                } else if let Err(error) = stopped {
                    outcome::failed("stop command", error)
                } else if limit.subsec_nanos() == 0 {
                    io::Error::other(format!("command exceeded {} seconds", limit.as_secs()))
                } else {
                    io::Error::other(format!(
                        "command exceeded {} milliseconds",
                        limit.as_millis()
                    ))
                };
                return Completion::TimedOut(error.into());
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;
    use std::time::Duration;

    use tempfile::TempDir;

    use super::Completion;
    use crate::limited_command;

    #[test]
    fn the_limit_stops_a_command_that_does_not_exit() -> io::Result<()> {
        let home = TempDir::new()?;
        let script = home.path().join("alert");
        fs::write(&script, "#!/bin/sh\nwhile :; do :; done\n")?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
        let result = limited_command::run(&mut Command::new(script), Duration::from_millis(20));
        assert!(matches!(result, Completion::TimedOut(_)));
        Ok(())
    }
}
