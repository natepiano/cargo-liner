//! The clients that run a Codex thread without the server of their account.

use std::ffi::OsStr;
use std::fs;
use std::ops::ControlFlow;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::path::PathBuf;

use super::constants::CODEX_HOME;
use super::constants::CONFIGURATION_OPTIONS;
use super::constants::DEFAULT_HOME;
use super::constants::NO_DAEMON;
use super::constants::PROGRAM_NAME;
use super::constants::RESUME;
use super::constants::USER_HOME;
use crate::budget::Budget;
use crate::process;
use crate::process::Pid;
use crate::process::ProcessError;
use crate::process::ProcessIdentity;
use crate::transport::RouteError;

/// How a client gets to its thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClientKind {
    /// It shows a thread of the server of its account.
    Daemon,
    /// It runs the thread itself, and it takes messages from the queue of its account.
    Standalone,
}

/// A program that opened one thread.
struct ClientProcess {
    process: ProcessIdentity,
    home:    PathBuf,
    kind:    ClientKind,
}

/// Finds each client in the account `home` that runs `thread` itself. A client that opened the
/// thread in another account is an error, because that account has another queue.
///
/// Only the command line names the thread. So this does not find a client that started a new thread
/// or opened it by a name. A client that changed to another thread later still counts for the first
/// one, and then only the receipt check shows that nobody reads the message.
pub(super) fn standalone(
    thread: &str,
    home: &Path,
    budget: &mut Budget,
) -> Result<Vec<ProcessIdentity>, RouteError> {
    let mut processes = Vec::new();
    for pid in process::named(PROGRAM_NAME, budget)? {
        match client(pid, thread, budget) {
            Ok(Some(client)) => {
                if !is_same_folder(&client.home, home)? {
                    return Err(RouteError::SeveralOwners);
                }
                if client.kind == ClientKind::Standalone {
                    processes.push(client.process);
                }
            },
            // The program ended, and another user can have its ID now.
            Ok(None) | Err(ProcessError::Gone(_) | ProcessError::OtherUser(_)) => {},
            Err(error) => return Err(error.into()),
        }
    }
    Ok(processes)
}

fn client(
    pid: Pid,
    thread: &str,
    budget: &mut Budget,
) -> Result<Option<ClientProcess>, ProcessError> {
    // The start comes first, so a new process with this ID later has another start.
    let start = process::process_start(pid, budget)?;
    let Some(kind) = kind(&process::arguments(pid, budget)?, thread) else {
        return Ok(None);
    };
    let mut variables = HomeVariables::default();
    process::visit_environment(pid, budget, |variable| variables.visit(variable))?;
    Ok(Some(ClientProcess {
        process: ProcessIdentity { pid, start },
        home: variables
            .account_home()
            .ok_or(ProcessError::Malformed(pid))?,
        kind,
    }))
}

/// The kind of the client when its arguments open `thread`.
///
/// A client with a configuration option can run without the server. When the server has the thread
/// too, `route::find_owner` then refuses the two owners. An option after a prompt that is longer
/// than the read of `process::arguments` is not seen.
fn kind(arguments: &[Vec<u8>], thread: &str) -> Option<ClientKind> {
    arguments
        .iter()
        .skip_while(|argument| *argument != RESUME.as_bytes())
        .any(|argument| argument == thread.as_bytes())
        .then(|| {
            let is_standalone = arguments.iter().any(|argument| {
                argument == NO_DAEMON.as_bytes()
                    || CONFIGURATION_OPTIONS
                        .iter()
                        .any(|option| argument.starts_with(option.as_bytes()))
            });
            if is_standalone {
                ClientKind::Standalone
            } else {
                ClientKind::Daemon
            }
        })
}

/// The variables that name the folder of the account.
#[derive(Debug, Default)]
struct HomeVariables {
    codex_home: Option<PathBuf>,
    user_home:  Option<PathBuf>,
}

impl HomeVariables {
    fn visit(&mut self, variable: &[u8]) -> ControlFlow<()> {
        let value = |name: &[u8]| {
            variable
                .strip_prefix(name)
                .filter(|value| !value.is_empty())
                .map(|value| PathBuf::from(OsStr::from_bytes(value)))
        };
        self.codex_home = value(CODEX_HOME);
        if self.codex_home.is_some() {
            return ControlFlow::Break(());
        }
        self.user_home = self.user_home.take().or_else(|| value(USER_HOME));
        ControlFlow::Continue(())
    }

    fn account_home(self) -> Option<PathBuf> {
        self.codex_home
            .or_else(|| self.user_home.map(|folder| folder.join(DEFAULT_HOME)))
    }
}

/// A folder of an account can be a symbolic link.
fn is_same_folder(one: &Path, other: &Path) -> Result<bool, RouteError> {
    Ok(one == other || fs::canonicalize(one)? == fs::canonicalize(other)?)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::ClientKind;
    use super::HomeVariables;
    use super::NO_DAEMON;
    use super::PROGRAM_NAME;
    use super::RESUME;
    use super::kind;
    use crate::transport::codex::fixture::THREAD;

    #[test]
    fn only_a_client_that_names_the_thread_is_found() {
        for (arguments, expected) in [
            (vec![PROGRAM_NAME, RESUME, THREAD], Some(ClientKind::Daemon)),
            (
                vec![PROGRAM_NAME, RESUME, NO_DAEMON, THREAD, "-C", "/a"],
                Some(ClientKind::Standalone),
            ),
            (
                vec![PROGRAM_NAME, "-c", "a=b", RESUME, THREAD],
                Some(ClientKind::Standalone),
            ),
            (
                vec![PROGRAM_NAME, RESUME, THREAD, "--config=a=b"],
                Some(ClientKind::Standalone),
            ),
            (vec![PROGRAM_NAME, RESUME, "--last"], None),
            (vec![PROGRAM_NAME, THREAD, RESUME], None),
            (vec![PROGRAM_NAME, "app-server"], None),
        ] {
            let bytes: Vec<_> = arguments
                .iter()
                .map(|argument| argument.as_bytes().to_vec())
                .collect();
            assert_eq!(kind(&bytes, THREAD), expected, "{arguments:?}");
        }
    }

    #[test]
    fn the_account_is_in_its_variable_or_in_the_folder_of_the_user() {
        for (variables, expected) in [
            (vec!["HOME=/a", "CODEX_HOME=/b", "HOME=/c"], Some("/b")),
            (vec!["CODEX_HOME=", "HOME=/a"], Some("/a/.codex")),
            (vec!["MY_HOME=/a", "HOME="], None),
        ] {
            let mut found = HomeVariables::default();
            for variable in &variables {
                if found.visit(variable.as_bytes()).is_break() {
                    break;
                }
            }
            assert_eq!(
                found.account_home(),
                expected.map(PathBuf::from),
                "{variables:?}"
            );
        }
    }
}
