//! The search for the running process of a Claude conversation.

use std::fs;
use std::io::Error;
use std::os::unix::fs::FileTypeExt;
use std::path::Path;
use std::path::PathBuf;

use serde_json::Value;

use super::constants::MAX_RECORDS;
use super::constants::RECORD_EXTENSION;
use super::session_record;
use super::session_record::RecordError;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::process;
use crate::process::Liveness;
use crate::process::Pid;
use crate::process::ProcessError;
use crate::process::ProcessStart;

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
    /// The budget is used up. This says nothing about the conversation.
    #[error("the search for the process of the conversation did not end")]
    Stopped(#[source] ReadError),
    #[error(transparent)]
    Process(ProcessError),
}

impl From<ProcessError> for SessionError {
    fn from(error: ProcessError) -> Self {
        match error {
            ProcessError::Budget { source, .. } => Self::Stopped(source),
            error => Self::Process(error),
        }
    }
}

/// Finds the one running process of the conversation `session` in the folder `sessions`.
pub(super) fn find(
    sessions: &Path,
    session: &str,
    budget: &mut Budget,
) -> Result<LiveSession, SessionError> {
    let mut found = None;
    let mut unreadable = None;
    for path in record_paths(sessions)? {
        let record = match session_record::read(&path, budget) {
            Ok(record) if record.session_id == session => record,
            // Claude removes the record of a process that ends.
            Ok(_) | Err(RecordError::Absent) => continue,
            Err(RecordError::Read(error @ (ReadError::Allowance(_) | ReadError::Deadline(_)))) => {
                return Err(SessionError::Stopped(error));
            },
            Err(error) => {
                unreadable = Some(error);
                continue;
            },
        };
        let socket = match record.messaging_socket_path {
            Value::String(path) if is_socket(Path::new(&path)) => PathBuf::from(path),
            Value::Null | Value::String(_) => continue,
            _ => {
                unreadable = Some(RecordError::Socket);
                continue;
            },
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
    use std::time::Duration;

    use serde_json::Value;
    use serde_json::json;
    use tempfile::TempDir;

    use super::LiveSession;
    use super::MAX_RECORDS;
    use super::RecordError;
    use super::SessionError;
    use super::find;
    use crate::bounded::ReadError;
    use crate::budget::Budget;
    use crate::budget::Deadline;
    use crate::budget::ReadAllowance;
    use crate::budget::tests;
    use crate::process as system_process;
    use crate::process::Pid;
    use crate::shared_fixture;
    use crate::transport::claude::constants::RECORD_LIMITS;

    const OTHER_SESSION: &str = "c-2";
    const RECORD: &str = "1.json";
    const SESSION: &str = "c-1";
    const SOCKET: &str = "a.sock";

    /// A folder of session records with one socket.
    struct Fixture {
        folder:    TempDir,
        _listener: UnixListener,
    }

    impl Fixture {
        fn new() -> Self {
            let folder = TempDir::new().unwrap();
            let listener = UnixListener::bind(folder.path().join(SOCKET)).unwrap();
            Self {
                folder,
                _listener: listener,
            }
        }

        fn write(&self, file: &str, text: &str) {
            fs::write(self.folder.path().join(file), text).unwrap();
        }

        fn write_record(&self, file: &str, changes: &Value) {
            self.write(file, &self.record(changes));
        }

        /// The record of this test process, with the values of `changes`.
        fn record(&self, changes: &Value) -> String {
            let live = self.live();
            let record = json!({
                "pid": live.pid,
                "sessionId": SESSION,
                "procStart": live.start,
                "messagingSocketPath": live.socket,
                "name": "builder",
            });
            shared_fixture::changed(record, changes).to_string()
        }

        fn live(&self) -> LiveSession {
            let pid = Pid::from(process::id());
            LiveSession {
                pid,
                start: system_process::process_start(pid, &mut tests::ample()).unwrap(),
                socket: self.folder.path().join(SOCKET),
            }
        }

        fn find(&self) -> Result<LiveSession, SessionError> { self.find_with(&mut tests::ample()) }

        fn find_with(&self, budget: &mut Budget) -> Result<LiveSession, SessionError> {
            find(self.folder.path(), SESSION, budget)
        }
    }

    #[test]
    fn the_running_process_of_the_conversation_is_found() {
        let fixture = Fixture::new();
        fixture.write_record(RECORD, &json!({}));
        fixture.write_record("2.json", &json!({ "sessionId": OTHER_SESSION }));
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
            json!({ "sessionId": OTHER_SESSION }),
            json!({ "procStart": "1" }),
            json!({ "messagingSocketPath": null }),
            json!({ "messagingSocketPath": SOCKET }),
            json!({ "messagingSocketPath": "/" }),
        ] {
            let fixture = Fixture::new();
            fixture.write_record(RECORD, &changes);
            assert!(
                matches!(fixture.find(), Err(SessionError::NotLive)),
                "{changes}"
            );
        }
        assert!(matches!(Fixture::new().find(), Err(SessionError::NotLive)));
    }

    #[test]
    fn a_record_that_cannot_be_read_is_not_an_absent_one() {
        for text in ["", "{}"] {
            let fixture = Fixture::new();
            fixture.write(RECORD, text);
            assert!(matches!(fixture.find(), Err(SessionError::Unreadable(_))));
        }
        let fixture = Fixture::new();
        fixture.write_record(RECORD, &json!({ "messagingSocketPath": 5 }));
        assert!(matches!(
            fixture.find(),
            Err(SessionError::Unreadable(RecordError::Socket))
        ));
    }

    #[test]
    fn a_record_above_the_size_limit_is_not_read() {
        for (bytes, is_found) in [
            (RECORD_LIMITS.bytes, true),
            (RECORD_LIMITS.bytes + 1, false),
        ] {
            let fixture = Fixture::new();
            // The spaces do not change the value of the record.
            let record = format!("{:<bytes$}", fixture.record(&json!({})));
            assert_eq!(record.len(), bytes);
            fixture.write(RECORD, &record);
            let result = fixture.find();
            if is_found {
                assert_eq!(result.unwrap(), fixture.live());
            } else {
                assert!(matches!(
                    result,
                    Err(SessionError::Unreadable(RecordError::Read(
                        ReadError::TooLarge
                    )))
                ));
            }
        }
    }

    #[test]
    fn the_search_stops_at_each_limit() {
        let fixture = Fixture::new();
        fixture.write_record(RECORD, &json!({}));
        let mut budget = tests::ample();
        budget.reads = ReadAllowance::new(8);
        assert!(matches!(
            fixture.find_with(&mut budget),
            Err(SessionError::Stopped(ReadError::Allowance(_)))
        ));
        let mut late = tests::ample();
        late.deadline = Deadline::after(Duration::ZERO);
        assert!(matches!(
            fixture.find_with(&mut late),
            Err(SessionError::Stopped(ReadError::Deadline(_)))
        ));

        for number in 0..MAX_RECORDS {
            fixture.write(&format!("a{number}.json"), "");
        }
        assert!(matches!(fixture.find(), Err(SessionError::TooManyRecords)));
    }
}
