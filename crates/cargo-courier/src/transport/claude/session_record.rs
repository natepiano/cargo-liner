//! The session records that Claude writes for its processes.

use std::io::Error;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::Value;

use super::constants::PARENT_STEPS;
use super::constants::RECORD_EXTENSION;
use super::constants::RECORD_LIMITS;
use super::constants::TOP_PROCESSES;
use crate::bounded;
use crate::bounded::ReadError;
use crate::bounded::json_shape;
use crate::bounded::json_shape::JsonError;
use crate::budget::Budget;
use crate::identity::Family;
use crate::identity::IdentityError;
use crate::identity::NativeId;
use crate::process;
use crate::process::Pid;
use crate::process::ProcessError;
use crate::process::ProcessStart;
use crate::support::regular_file;

/// The part of a session record that identifies the conversation of a process.
///
/// The record of an earlier process with the same `Pid` can stay, so a user must also compare the
/// start.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionRecord {
    pub(crate) pid:                   Pid,
    pub(super) session_id:            String,
    pub(super) proc_start:            ProcessStart,
    /// `null` when the process accepts no messages. Only `live_session::find` and
    /// `live_session::courier_socket` use the path, so another form does not make the record
    /// unusable for the search of a parent process.
    #[serde(default)]
    pub(super) messaging_socket_path: Value,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum RecordError {
    #[error("the session record does not exist")]
    Absent,
    #[error("the session record is not readable")]
    Read(#[from] ReadError),
    #[error("the session record has an unknown form")]
    Form(#[from] JsonError),
    #[error("the `messagingSocketPath` of the session record has an unknown form")]
    Socket,
}

impl From<Error> for RecordError {
    fn from(error: Error) -> Self {
        if error.kind() == ErrorKind::NotFound {
            Self::Absent
        } else {
            Self::Read(ReadError::Io(error))
        }
    }
}

/// A running Claude process and its conversation.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SessionProcess {
    pub(super) pid:     Pid,
    pub(super) start:   ProcessStart,
    pub(crate) session: NativeId,
}

/// Why the search of the parent processes gives no answer.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ParentError {
    #[error("`{}` cannot be used", .path.display())]
    Record {
        path:   PathBuf,
        source: RecordError,
    },
    #[error("`{}` names no valid conversation", .path.display())]
    Session {
        path:   PathBuf,
        source: IdentityError,
    },
    #[error("a parent process of the command is not known")]
    Process(#[from] ProcessError),
    #[error("the command has more than {PARENT_STEPS} parent processes")]
    ManyParents,
}

/// The nearest parent of `process` that has a session record in the folder `sessions`, or `None`
/// when no parent has one.
///
/// macOS does not show the parent of another user's process, for example of a `login` process of
/// root above a terminal. The search ends there with `None`, because it cannot find a session of
/// this user above such a process.
pub(crate) fn find_parent(
    process: Pid,
    sessions: &Path,
    budget: &mut Budget,
) -> Result<Option<SessionProcess>, ParentError> {
    let mut pid = process;
    for _ in 0..PARENT_STEPS {
        pid = match process::parent(pid, budget) {
            Ok(parent) => parent,
            Err(ProcessError::OtherUser(_)) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if let Some(found) = session_of(pid, sessions, budget)? {
            return Ok(Some(found));
        }
        if TOP_PROCESSES.map(Pid::from).contains(&pid) {
            return Ok(None);
        }
    }
    Err(ParentError::ManyParents)
}

/// The path of the record of the process `pid` in the folder `sessions`.
pub(super) fn path(pid: Pid, sessions: &Path) -> PathBuf {
    sessions.join(format!("{pid}.{RECORD_EXTENSION}"))
}

pub(super) fn read(path: &Path, budget: &mut Budget) -> Result<SessionRecord, RecordError> {
    let text = bounded::read_capped(regular_file::open(path)?, RECORD_LIMITS.bytes, budget)?;
    Ok(json_shape::parse(&text, RECORD_LIMITS)?)
}

/// The process `pid` with the conversation of its record in the folder `sessions`. The record of an
/// earlier process with the same `pid` says nothing, also when the process is now one of another
/// user.
fn session_of(
    pid: Pid,
    sessions: &Path,
    budget: &mut Budget,
) -> Result<Option<SessionProcess>, ParentError> {
    let path = path(pid, sessions);
    let record = match read(&path, budget) {
        Ok(record) => record,
        Err(RecordError::Absent) => return Ok(None),
        Err(source) => return Err(ParentError::Record { path, source }),
    };
    if record.pid != pid {
        return Ok(None);
    }
    match process::process_start(pid, budget) {
        Ok(start) if start == record.proc_start => {},
        Ok(_) | Err(ProcessError::OtherUser(_)) => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let session = NativeId::new(Family::Claude, &record.session_id)
        .map_err(|source| ParentError::Session { path, source })?;
    Ok(Some(SessionProcess {
        pid,
        start: record.proc_start,
        session,
    }))
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::process;

    use serde_json::json;
    use tempfile::TempDir;

    use super::NativeId;
    use super::Pid;
    use super::RECORD_EXTENSION;
    use super::SessionProcess;
    use super::session_of;
    use crate::budget::tests;
    use crate::process as system_process;
    use crate::shared_fixture;

    #[test]
    fn a_record_of_another_process_is_not_a_session() {
        let folder = TempDir::new().unwrap();
        let pid = Pid::from(process::id());
        let start = system_process::process_start(pid, &mut tests::ample()).unwrap();
        let record = json!({ "pid": pid, "sessionId": "c-1", "procStart": start });
        let session = || session_of(pid, folder.path(), &mut tests::ample()).unwrap();
        assert_eq!(session(), None);

        let path = folder.path().join(format!("{pid}.{RECORD_EXTENSION}"));
        for changes in [json!({ "procStart": "1" }), json!({ "pid": 1 })] {
            let record = shared_fixture::changed(record.clone(), &changes);
            shared_fixture::replace_file(&path, &record.to_string());
            assert_eq!(session(), None, "{changes}");
        }
        shared_fixture::replace_file(&path, &record.to_string());
        assert_eq!(
            session(),
            Some(SessionProcess {
                pid,
                start,
                session: NativeId::Claude("c-1".to_owned()),
            })
        );
    }

    /// The first process belongs to root. macOS does not show its record to another user.
    #[test]
    fn a_record_with_the_id_of_the_first_process_is_not_a_session() {
        let folder = TempDir::new().unwrap();
        let pid = Pid::from(1);
        let record = json!({ "pid": pid, "sessionId": "c-1", "procStart": "earlier" });
        let path = folder.path().join(format!("{pid}.{RECORD_EXTENSION}"));
        shared_fixture::replace_file(&path, &record.to_string());
        let session = session_of(pid, folder.path(), &mut tests::ample()).unwrap();
        assert_eq!(session, None);
    }
}
