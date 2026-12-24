//! The session records that Claude writes for its processes.

use std::fs;
use std::fs::File;
use std::io::Error;
use std::io::ErrorKind;
use std::os::unix::fs::FileTypeExt;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;

use super::constants::MAX_RECORDS;
use super::constants::RECORD_EXTENSION;
use super::constants::RECORD_LIMITS;
use crate::bounded;
use crate::bounded::ReadError;
use crate::bounded::json_shape;
use crate::bounded::json_shape::JsonError;
use crate::budget::Budget;
use crate::process;
use crate::process::Liveness;
use crate::process::Pid;
use crate::process::ProcessError;
use crate::process::ProcessStart;

/// The part of a session record that identifies the conversation of a process.
///
/// The record of an earlier process with the same `Pid` can stay, so a user must also compare the
/// start.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionRecord {
    pub(crate) pid:        Pid,
    pub(crate) session_id: String,
    pub(crate) proc_start: ProcessStart,
    /// Absent when the process accepts no messages.
    messaging_socket_path: Option<PathBuf>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum RecordError {
    #[error("the session record does not exist")]
    Absent,
    #[error("the session record is not readable")]
    Read(#[from] ReadError),
    #[error("the session record has an unknown form")]
    Form(#[from] JsonError),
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

pub(crate) fn read(path: &Path, budget: &mut Budget) -> Result<SessionRecord, RecordError> {
    let text = bounded::read_capped(File::open(path)?, RECORD_LIMITS.bytes, budget)?;
    Ok(json_shape::parse(&text, RECORD_LIMITS)?)
}

/// The running process of a conversation and the socket that accepts its messages.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct LiveSession {
    pub(super) pid:    Pid,
    pub(super) start:  ProcessStart,
    pub(super) socket: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum SessionError {
    #[error("no running Claude process accepts messages for this conversation")]
    NotLive,
    #[error("more than one Claude process has this conversation")]
    Ambiguous,
    #[error("the folder has more than {MAX_RECORDS} session records")]
    TooManyRecords,
    #[error("the folder of the session records is not readable")]
    Folder(#[source] Error),
    /// A record that is not readable can be the record of the conversation.
    #[error("no readable session record has this conversation")]
    Unreadable(#[source] RecordError),
    #[error(transparent)]
    Process(#[from] ProcessError),
}

/// Finds the one running process of the conversation `session` in the folder `sessions`.
#[cfg_attr(not(test), expect(dead_code, reason = "first user: the Claude route"))]
pub(super) fn find(
    sessions: &Path,
    session: &str,
    budget: &mut Budget,
) -> Result<LiveSession, SessionError> {
    let mut found = None;
    let mut unreadable = None;
    for path in record_paths(sessions)? {
        let record = match read(&path, budget) {
            Ok(record) if record.session_id == session => record,
            // Claude removes the record of a process that ends.
            Ok(_) | Err(RecordError::Absent) => continue,
            Err(error @ RecordError::Read(ReadError::Allowance(_) | ReadError::Deadline(_))) => {
                return Err(SessionError::Unreadable(error));
            },
            Err(error) => {
                unreadable = Some(error);
                continue;
            },
        };
        let Some(socket) = record.messaging_socket_path.filter(|path| is_socket(path)) else {
            continue;
        };
        if process::liveness(record.pid, &record.proc_start, budget)? != Liveness::Alive {
            continue;
        }
        let live = LiveSession {
            pid: record.pid,
            start: record.proc_start,
            socket,
        };
        if found.replace(live).is_some() {
            return Err(SessionError::Ambiguous);
        }
    }
    found.ok_or_else(|| unreadable.map_or(SessionError::NotLive, SessionError::Unreadable))
}

/// The other files of the folder are not session records.
fn record_paths(sessions: &Path) -> Result<Vec<PathBuf>, SessionError> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(sessions).map_err(SessionError::Folder)? {
        let path = entry.map_err(SessionError::Folder)?.path();
        if path.extension().is_none_or(|name| name != RECORD_EXTENSION) {
            continue;
        }
        if paths.len() == MAX_RECORDS {
            return Err(SessionError::TooManyRecords);
        }
        paths.push(path);
    }
    Ok(paths)
}

fn is_socket(path: &Path) -> bool {
    path.is_absolute() && fs::metadata(path).is_ok_and(|file| file.file_type().is_socket())
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::os::unix::net::UnixListener;
    use std::process;

    use serde_json::Value;
    use serde_json::json;
    use tempfile::TempDir;

    use super::LiveSession;
    use super::MAX_RECORDS;
    use super::RECORD_LIMITS;
    use super::RecordError;
    use super::SessionError;
    use super::find;
    use crate::bounded::ReadError;
    use crate::budget::Budget;
    use crate::budget::ReadAllowance;
    use crate::budget::tests;
    use crate::process as system_process;
    use crate::process::Pid;

    /// A folder of session records with one socket.
    struct Fixture {
        folder:    TempDir,
        _listener: UnixListener,
    }

    impl Fixture {
        fn new() -> Self {
            let folder = TempDir::new().unwrap();
            let listener = UnixListener::bind(folder.path().join("a.sock")).unwrap();
            Self {
                folder,
                _listener: listener,
            }
        }

        fn write(&self, file: &str, text: &str) {
            fs::write(self.folder.path().join(file), text).unwrap();
        }

        /// The record of this test process, with the values of `changes`.
        fn write_record(&self, file: &str, changes: &Value) {
            let live = self.live();
            let mut record = json!({
                "pid": live.pid,
                "sessionId": "c-1",
                "procStart": live.start,
                "messagingSocketPath": live.socket,
                "name": "builder",
            });
            for (key, value) in changes.as_object().unwrap() {
                record[key] = value.clone();
            }
            self.write(file, &record.to_string());
        }

        fn live(&self) -> LiveSession {
            let pid = Pid::from(process::id());
            LiveSession {
                pid,
                start: system_process::process_start(pid, &mut tests::ample()).unwrap(),
                socket: self.folder.path().join("a.sock"),
            }
        }

        fn find(&self) -> Result<LiveSession, SessionError> { self.find_with(&mut tests::ample()) }

        fn find_with(&self, budget: &mut Budget) -> Result<LiveSession, SessionError> {
            find(self.folder.path(), "c-1", budget)
        }
    }

    #[test]
    fn the_running_process_of_the_conversation_is_found() {
        let fixture = Fixture::new();
        fixture.write_record("1.json", &json!({}));
        fixture.write_record("2.json", &json!({ "sessionId": "c-2" }));
        // A damaged record of another process does not hide the conversation.
        fixture.write("3.json", "{");
        fixture.write("1.a.key", "{");
        assert_eq!(fixture.find().unwrap(), fixture.live());

        fixture.write_record("4.json", &json!({}));
        assert!(matches!(fixture.find(), Err(SessionError::Ambiguous)));
    }

    #[test]
    fn a_record_without_a_process_that_accepts_messages_is_not_live() {
        for changes in [
            json!({ "sessionId": "c-2" }),
            json!({ "procStart": "1" }),
            json!({ "messagingSocketPath": null }),
            json!({ "messagingSocketPath": "a.sock" }),
            json!({ "messagingSocketPath": "/" }),
        ] {
            let fixture = Fixture::new();
            fixture.write_record("1.json", &changes);
            assert!(
                matches!(fixture.find(), Err(SessionError::NotLive)),
                "{changes}"
            );
        }
        assert!(matches!(Fixture::new().find(), Err(SessionError::NotLive)));
    }

    #[test]
    fn a_record_that_cannot_be_read_is_not_an_absent_one() {
        let large = json!({ "name": "a".repeat(RECORD_LIMITS.bytes) }).to_string();
        for text in ["", "{}", large.as_str()] {
            let fixture = Fixture::new();
            fixture.write("1.json", text);
            assert!(matches!(fixture.find(), Err(SessionError::Unreadable(_))));
        }
    }

    #[test]
    fn the_search_stops_at_each_limit() {
        let fixture = Fixture::new();
        fixture.write_record("1.json", &json!({}));
        let mut budget = tests::ample();
        budget.reads = ReadAllowance::new(8);
        assert!(matches!(
            fixture.find_with(&mut budget),
            Err(SessionError::Unreadable(RecordError::Read(
                ReadError::Allowance(_)
            )))
        ));

        for number in 0..MAX_RECORDS {
            fixture.write(&format!("a{number}.json"), "");
        }
        assert!(matches!(fixture.find(), Err(SessionError::TooManyRecords)));
    }
}
