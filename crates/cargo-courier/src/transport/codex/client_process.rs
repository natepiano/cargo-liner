//! The clients that run a Codex thread without the server of their account.

use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::ops::ControlFlow;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::path::PathBuf;

use super::constants::APP_SERVER;
use super::constants::CODEX_HOME;
use super::constants::DEFAULT_HOME;
use super::constants::HISTORY_PREFIX;
use super::constants::HISTORY_SUFFIX;
use super::constants::PROGRAM_NAME;
use super::constants::SESSIONS;
use super::constants::THREAD_LENGTH;
use super::constants::USER_HOME;
use super::owners::PossibleOwner;
use super::owners::StandaloneOwners;
use crate::bounded::file_tail::Cursor;
use crate::budget::Budget;
use crate::identity;
use crate::process;
use crate::process::Pid;
use crate::process::ProcessError;
use crate::process::ProcessIdentity;
use crate::transport::RouteError;

/// The histories that a program has open for writing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenHistory {
    None,
    OfThread,
    Other,
    Both,
}

/// The role of a program that can own the thread.
enum HistoryWriter {
    None,
    /// This client also writes another history.
    PossibleOwner,
    Client(ClientProcess),
    AppServer,
}

struct ClientProcess {
    process: ProcessIdentity,
    account: PathBuf,
}

/// The server whose own history writes the search must skip.
#[derive(Clone, Copy)]
pub(super) enum AccountServer {
    Connected(Pid),
    Absent,
}

/// Finds clients that write this history. The connected server can also write it.
/// Another writer with an exact `app-server` argument counts as a competing owner.
/// The search reads only the start of the command line that `process::arguments` gives. It can miss
/// a later argument.
pub(super) fn standalone(
    history: &Cursor,
    home: &Path,
    server: AccountServer,
    budget: &mut Budget,
) -> Result<StandaloneOwners, RouteError> {
    let sessions = match fs::canonicalize(home.join(SESSIONS)) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(StandaloneOwners::default()),
        result => result?,
    };
    let mut standalone_owners = StandaloneOwners::default();
    for pid in process::named(PROGRAM_NAME, budget)? {
        if matches!(server, AccountServer::Connected(id) if id == pid) {
            continue;
        }
        match client(pid, history, &sessions, budget) {
            Ok(HistoryWriter::Client(ClientProcess { process, account })) => {
                if !is_same_folder(&account, home)? {
                    return Err(RouteError::SeveralOwners);
                }
                standalone_owners.proven.push(process);
            },
            Ok(HistoryWriter::PossibleOwner) => standalone_owners.possible = PossibleOwner::Present,
            Ok(HistoryWriter::AppServer) => return Err(RouteError::SeveralOwners),
            // Another user can have the ID of a process that ended.
            Ok(HistoryWriter::None) | Err(ProcessError::Gone(_) | ProcessError::OtherUser(_)) => {},
            Err(error) => return Err(error.into()),
        }
    }
    Ok(standalone_owners)
}

fn client(
    pid: Pid,
    history: &Cursor,
    sessions: &Path,
    budget: &mut Budget,
) -> Result<HistoryWriter, ProcessError> {
    let process = ProcessIdentity {
        pid,
        start: process::process_start(pid, budget)?,
    };
    let open = has_thread(&process, history, sessions, budget)?;
    if matches!(open, OpenHistory::None | OpenHistory::Other) {
        return Ok(HistoryWriter::None);
    }
    let arguments = process::arguments(pid, budget)?;
    if arguments.iter().any(|argument| argument == APP_SERVER) {
        return Ok(HistoryWriter::AppServer);
    }
    if open == OpenHistory::Both {
        process::executable(pid)?;
        return Ok(HistoryWriter::PossibleOwner);
    }
    let mut variables = HomeVariables::default();
    process::visit_environment(pid, budget, |variable| variables.visit(variable))?;
    // The kernel can cut the environment short when the process ends.
    process::executable(pid)?;
    let account = variables
        .account_home()
        .ok_or(ProcessError::Malformed(pid))?;
    Ok(HistoryWriter::Client(ClientProcess { process, account }))
}

/// A client can change threads between the proof and the write.
pub(super) fn require_thread(
    client: &ProcessIdentity,
    history: &Cursor,
    home: &Path,
    budget: &mut Budget,
) -> Result<(), RouteError> {
    let sessions = fs::canonicalize(home.join(SESSIONS)).map_err(|error| match error.kind() {
        ErrorKind::NotFound => RouteError::NoServer,
        _ => error.into(),
    })?;
    match has_thread(client, history, &sessions, budget) {
        Ok(OpenHistory::OfThread) => Ok(()),
        Ok(OpenHistory::None | OpenHistory::Other | OpenHistory::Both)
        | Err(ProcessError::Gone(_) | ProcessError::OtherUser(_)) => Err(RouteError::NoServer),
        Err(error) => Err(error.into()),
    }
}

fn has_thread(
    client: &ProcessIdentity,
    history: &Cursor,
    sessions: &Path,
    budget: &mut Budget,
) -> Result<OpenHistory, ProcessError> {
    let mut open = OpenHistory::None;
    process::visit_writable_files(
        client.pid,
        budget,
        |path| path.starts_with(sessions) && is_history(path),
        |metadata| {
            open = match (open, history.identifies(metadata)) {
                (OpenHistory::None, true) => OpenHistory::OfThread,
                (OpenHistory::None, false) => OpenHistory::Other,
                (OpenHistory::Other, true) | (OpenHistory::OfThread, false) => OpenHistory::Both,
                (known, _) => known,
            };
        },
    )?;
    let start = process::process_start(client.pid, budget)?;
    Ok(if start == client.start {
        open
    } else {
        OpenHistory::None
    })
}

fn is_history(path: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    let name = name.as_encoded_bytes();
    let Some(stem) = name.strip_suffix(HISTORY_SUFFIX.as_bytes()) else {
        return false;
    };
    stem.starts_with(HISTORY_PREFIX.as_bytes())
        && str::from_utf8(&stem[stem.len().saturating_sub(THREAD_LENGTH)..])
            .ok()
            .and_then(identity::canonical_uuid)
            .is_some()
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

    use super::HomeVariables;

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
