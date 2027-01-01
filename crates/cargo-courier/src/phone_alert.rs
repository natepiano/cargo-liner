//! Notify a person once when neither mailbox receives program mail.

use std::io;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use crate::cli::output;
use crate::config;
use crate::config::SettingFault;
use crate::constants;
use crate::identity::MessageId;
use crate::journal;
use crate::limited_command;
use crate::limited_command::Completion;
use crate::mailbox;
use crate::mailbox::LockMode;
use crate::outcome;
use crate::outcome::Problem;

const MARK: &str = "cargo-courier-phone-alert";

pub(crate) fn clear_if(has_room: impl FnOnce() -> Result<bool, Problem>) {
    let path = constants::runtime_folder().join(MARK);
    if let Err(error) = clear_mark(&path, has_room) {
        output::error(format_args!("cannot clear the phone alert mark: {error}"));
    }
}

fn clear_mark(
    path: &Path,
    has_room: impl FnOnce() -> Result<bool, Problem>,
) -> Result<(), Problem> {
    let mut file = match mailbox::lock(path, LockMode::Existing) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    // Release the mark lock before the mailbox check. Only clear the ID we read.
    let mut id = Vec::new();
    file.read_to_end(&mut id)?;
    drop(file);
    if !id.is_empty() && has_room()? {
        clear_matching(path, &id)?;
    }
    Ok(())
}

fn claim(path: &Path, id: &[u8]) -> io::Result<bool> {
    let mut file = mailbox::lock(path, LockMode::Create)?;
    if file.metadata()?.len() != 0 {
        return Ok(false);
    }
    if let Err(error) = file.write_all(id) {
        file.set_len(0)?;
        return Err(error);
    }
    Ok(true)
}

// A successful send and a new fault can occur while the command runs.
fn clear_matching(path: &Path, id: &[u8]) -> io::Result<()> {
    let mut file = mailbox::lock(path, LockMode::Existing)?;
    if file.metadata()?.len() == id.len() as u64 {
        let mut current = vec![0; id.len()];
        file.read_exact(&mut current)?;
        if current == id {
            file.set_len(0)?;
        }
    }
    Ok(())
}

fn command(line: &str) -> Result<Command, Problem> {
    let mut words = line.split(' ').filter(|word| !word.is_empty());
    let first = words
        .next()
        .ok_or_else(|| Problem::refuse("empty phone command"))?;
    let path = first.strip_prefix("~/").map_or_else(
        || Ok(PathBuf::from(first)),
        |name| constants::in_home(name.trim_start_matches('/')).map_err(Problem::refuse),
    )?;
    let mut command = Command::new(path);
    command.args(words);
    Ok(command)
}

fn run(
    socket: &Path,
    line: &str,
    program: &str,
    to: &str,
    reason: &str,
    limit: Result<Duration, SettingFault>,
) -> Result<(), Problem> {
    let mut command = command(line)?;
    for (key, text) in [("program", program), ("recipient", to), ("reason", reason)] {
        let value: String = outcome::one_line(text).chars().take(200).collect();
        command.arg("--value").arg(format!("{key}={value}"));
    }
    match limit {
        Ok(duration) => match limited_command::run(&mut command, duration) {
            Completion::Success => {},
            Completion::Failed(error) => return Err(error),
            Completion::TimedOut(error) => journal::error(socket, &format!("phone alert: {error}")),
        },
        Err(fault) => {
            // The command must continue after send exits.
            drop(limited_command::start(&mut command)?);
            journal::error(socket, &format!("phone alert has no time limit: {fault}"));
        },
    }
    Ok(())
}

fn alert(
    socket: &Path,
    mark: &Path,
    line: &str,
    program: &str,
    to: &str,
    problem: &Problem,
    limit: Result<Duration, SettingFault>,
) {
    let id = MessageId::new().to_string();
    let claimed = claim(mark, id.as_bytes());
    if matches!(claimed, Ok(false)) {
        return;
    }
    if let Err(error) = run(socket, line, program, to, &problem.short_reason(), limit) {
        if claimed.is_ok()
            && let Err(fault) = clear_matching(mark, id.as_bytes())
        {
            journal::error(
                socket,
                &format!("cannot clear the phone alert mark: {fault}"),
            );
        }
        journal::error(socket, &format!("phone alert: {error}"));
    }
}

pub(crate) fn send(socket: &Path, program: &str, to: &str, problem: &Problem) {
    if let Ok(line) = config::phone_command() {
        let mark = constants::runtime_folder().join(MARK);
        let limit = config::command_seconds().map(Duration::from_secs);
        alert(socket, &mark, &line, program, to, problem, limit);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::fs::OpenOptions;
    use std::io;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    use tempfile::TempDir;

    use crate::outcome::Problem;
    use crate::phone_alert;

    #[test]
    fn the_room_check_can_lock_and_replace_the_mark() -> Result<(), Problem> {
        let folder = TempDir::new()?;
        let mark = folder.path().join(phone_alert::MARK);
        fs::write(&mark, b"old")?;
        phone_alert::clear_mark(&mark, || {
            let mut file = OpenOptions::new().write(true).open(&mark)?;
            assert!(file.try_lock().is_ok(), "the mark is still locked");
            file.write_all(b"new")?;
            Ok(true)
        })?;
        assert_eq!(fs::read(mark)?, b"new");
        Ok(())
    }

    #[test]
    fn an_old_failure_preserves_a_new_alert_mark() -> io::Result<()> {
        let folder = TempDir::new()?;
        let mark = folder.path().join(phone_alert::MARK);
        fs::write(&mark, b"new")?;
        phone_alert::clear_matching(&mark, b"old")?;
        assert_eq!(fs::read(mark)?, b"new");
        Ok(())
    }

    #[test]
    fn a_timeout_keeps_the_mark() -> io::Result<()> {
        let folder = TempDir::new()?;
        let mark = folder.path().join(phone_alert::MARK);
        let script = folder.path().join("alert");
        fs::write(&script, "#!/bin/sh\nwhile :; do :; done\n")?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
        let line = script.to_string_lossy();
        // A space would start another file.
        assert!(!line.contains(' '), "{line}");
        phone_alert::alert(
            &folder.path().join("absent"),
            &mark,
            &line,
            "check",
            "reader",
            &Problem::refuse("full"),
            Ok(Duration::from_millis(20)),
        );
        assert!(mark.metadata()?.len() > 0);
        Ok(())
    }
}
