//! The search for the running process of a Claude conversation.

use std::cell::Cell;
use std::fs;
use std::io::Error;
use std::os::unix::fs::FileTypeExt;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;

use super::constants::MAX_RECORDS;
use super::constants::MAX_SEARCH_BYTES;
use super::constants::NEAR_LIMIT_BYTES;
use super::constants::RECORD_EXTENSION;
use super::endpoint::Endpoint;
use super::matches::Matches;
use super::session_record;
use super::session_record::RecordError;
use super::session_record::SessionRecord;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::identity::NativeId;
use crate::process::Liveness;
use crate::process::ProcessError;
use crate::process::ProcessIdentity;
use crate::transport::SessionRecords;

/// The running process of a conversation and the socket that accepts its messages.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct LiveSession {
    pub(super) process: ProcessIdentity,
    pub(super) socket:  PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum SessionError {
    #[error("no running Claude process accepts messages for this conversation")]
    NotLive,
    #[error("more than one Claude process has this conversation")]
    Ambiguous,
    #[error("another Claude process has this conversation now")]
    OtherProcess,
    #[error("the folder has more than {MAX_RECORDS} session records")]
    TooManyRecords,
    /// The search did not read each record, so this says nothing about the conversation.
    #[error("the session records have more than {MAX_SEARCH_BYTES} bytes")]
    TooManyBytes,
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

impl From<RecordError> for SessionError {
    fn from(error: RecordError) -> Self {
        match error {
            RecordError::Absent => Self::NotLive,
            RecordError::Read(error @ (ReadError::Allowance(_) | ReadError::Deadline(_))) => {
                Self::Stopped(error)
            },
            error => Self::Unreadable(error),
        }
    }
}

/// The bytes of the largest complete search since the last look at this value. More bytes than
/// `MAX_SEARCH_BYTES` stand for a search that stopped at this limit.
#[derive(Debug, Default)]
pub(super) struct LargestSearch(Cell<Option<u64>>);

impl LargestSearch {
    fn record(&self, bytes: u64) { self.0.set(self.0.get().max(Some(bytes))); }

    pub(super) fn take(&self) -> SessionRecords {
        match self.0.take() {
            None => SessionRecords::NotSearched,
            Some(bytes) if bytes > MAX_SEARCH_BYTES => SessionRecords::AboveLimit {
                limit: MAX_SEARCH_BYTES,
            },
            Some(bytes) if bytes > NEAR_LIMIT_BYTES => SessionRecords::NearLimit {
                bytes,
                limit: MAX_SEARCH_BYTES,
            },
            Some(_) => SessionRecords::Small,
        }
    }
}

/// What the read of all records gives for one conversation.
struct Search {
    /// The records of the conversation.
    records:   Vec<SessionRecord>,
    /// The error when no record gives a running process.
    not_found: SessionError,
}

/// Whether a process accepts messages.
enum MessageSocket {
    Open(PathBuf),
    Closed,
}

/// The socket of the Courier session, from the one record of the process of `endpoint`.
///
/// `Endpoint::of_holder` proves that this process runs. This function does not look for a second
/// process of the conversation.
pub(super) fn courier_socket(
    sessions: &Path,
    endpoint: &Endpoint,
    budget: &mut Budget,
) -> Result<PathBuf, SessionError> {
    let (NativeId::Claude(session) | NativeId::Codex(session)) = &endpoint.session;
    let record = session_record::read(&session_record::path(endpoint.pid, sessions), budget)?;
    if (record.pid, &record.proc_start, &record.session_id)
        != (endpoint.pid, &endpoint.start, session)
    {
        return Err(SessionError::NotLive);
    }
    match message_socket(record.messaging_socket_path)? {
        MessageSocket::Open(socket) => Ok(socket),
        MessageSocket::Closed => Err(SessionError::NotLive),
    }
}

/// Finds the one running process of the conversation `session` in the folder `sessions`. It gives
/// `largest_search` the bytes of a search that read each record or stopped at `MAX_SEARCH_BYTES`.
pub(super) fn find(
    sessions: &Path,
    session: &str,
    largest_search: &LargestSearch,
    budget: &mut Budget,
) -> Result<LiveSession, SessionError> {
    let left = budget.reads.remaining();
    let result = budget.with_part(MAX_SEARCH_BYTES + 1, Duration::MAX, |part| {
        search(sessions, session, part, Matches::All)
    });
    let Search {
        records,
        mut not_found,
    } = match result {
        // The attempt had enough bytes, so the limit of the search stopped it.
        Err(SessionError::Stopped(ReadError::Allowance(_))) if left > MAX_SEARCH_BYTES => {
            largest_search.record(MAX_SEARCH_BYTES + 1);
            return Err(SessionError::TooManyBytes);
        },
        result => result?,
    };
    largest_search.record(left - budget.reads.remaining());

    let mut found = None;
    for record in records {
        let socket = match message_socket(record.messaging_socket_path) {
            Ok(MessageSocket::Open(socket)) => socket,
            Ok(MessageSocket::Closed) => continue,
            Err(error) => {
                not_found = SessionError::Unreadable(error);
                continue;
            },
        };
        let process = ProcessIdentity {
            pid:   record.pid,
            start: record.proc_start,
        };
        if process.liveness(budget)? != Liveness::Alive {
            continue;
        }
        if found.replace(LiveSession { process, socket }).is_some() {
            return Err(SessionError::Ambiguous);
        }
    }
    found.ok_or(not_found)
}

pub(super) enum RecordMatch {
    Found,
    Absent,
}

/// A record alone proves that Claude knows the conversation.
pub(super) fn find_record(
    sessions: &Path,
    session: &str,
    budget: &mut Budget,
) -> Result<RecordMatch, SessionError> {
    let result = search(sessions, session, budget, Matches::First)?;
    match (result.records.is_empty(), result.not_found) {
        (false, _) => Ok(RecordMatch::Found),
        (true, SessionError::NotLive) => Ok(RecordMatch::Absent),
        (true, error) => Err(error),
    }
}

fn search(
    sessions: &Path,
    session: &str,
    budget: &mut Budget,
    matches: Matches,
) -> Result<Search, SessionError> {
    let mut records = Vec::new();
    let mut not_found = SessionError::NotLive;
    for path in record_paths(sessions, budget, matches)? {
        check_deadline(matches, budget)?;
        match session_record::read(&path, budget) {
            Ok(record) if record.session_id == session => {
                records.push(record);
                if matches!(matches, Matches::First) {
                    break;
                }
            },
            // Claude removes the record of a process that ends.
            Ok(_) | Err(RecordError::Absent) => {},
            Err(error) => match SessionError::from(error) {
                error @ SessionError::Stopped(_) => return Err(error),
                error => not_found = error,
            },
        }
    }
    Ok(Search { records, not_found })
}

/// A failed open can skip the deadline check in the file reader.
fn check_deadline(matches: Matches, budget: &Budget) -> Result<(), SessionError> {
    if matches!(matches, Matches::First) {
        budget
            .deadline
            .remaining()
            .map_err(|error| SessionError::Stopped(error.into()))?;
    }
    Ok(())
}

/// The other files of the folder are not session records.
fn record_paths(
    sessions: &Path,
    budget: &Budget,
    matches: Matches,
) -> Result<Vec<PathBuf>, SessionError> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(sessions).map_err(SessionError::Folder)? {
        check_deadline(matches, budget)?;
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

/// Reads the `messagingSocketPath` of a record.
fn message_socket(path: Value) -> Result<MessageSocket, RecordError> {
    match path {
        Value::String(path) if is_socket(Path::new(&path)) => {
            Ok(MessageSocket::Open(PathBuf::from(path)))
        },
        Value::Null | Value::String(_) => Ok(MessageSocket::Closed),
        _ => Err(RecordError::Socket),
    }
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
    use std::path::PathBuf;
    use std::time::Duration;

    use anyhow::Context;
    use serde_json::Value;
    use serde_json::json;
    use tempfile::TempDir;

    use super::Endpoint;
    use super::LargestSearch;
    use super::LiveSession;
    use super::MAX_RECORDS;
    use super::MAX_SEARCH_BYTES;
    use super::NEAR_LIMIT_BYTES;
    use super::NativeId;
    use super::ProcessIdentity;
    use super::RECORD_EXTENSION;
    use super::RecordError;
    use super::SessionError;
    use super::SessionRecords;
    use super::courier_socket;
    use super::find;
    use crate::bounded::ReadError;
    use crate::budget::Budget;
    use crate::budget::Deadline;
    use crate::budget::ReadAllowance;
    use crate::budget::tests;
    use crate::shared_fixture;
    use crate::transport::claude::Conversation;
    use crate::transport::claude::constants::RECORD_LIMITS;

    const OTHER_SESSION: &str = "c-2";
    const RECORD: &str = "1.json";
    const SESSION: &str = "c-1";
    const SOCKET: &str = "a.sock";

    /// A folder of session records with one socket.
    struct Fixture {
        folder:         TempDir,
        largest_search: LargestSearch,
        _listener:      UnixListener,
    }

    impl Fixture {
        fn new() -> Self {
            let folder = TempDir::new().unwrap();
            let listener = UnixListener::bind(folder.path().join(SOCKET)).unwrap();
            Self {
                folder,
                largest_search: LargestSearch::default(),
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
                "pid": live.process.pid,
                "sessionId": SESSION,
                "procStart": live.process.start,
                "messagingSocketPath": live.socket,
                "name": "builder",
            });
            shared_fixture::changed(record, changes).to_string()
        }

        fn live(&self) -> LiveSession {
            LiveSession {
                process: ProcessIdentity::current(&mut tests::ample()).unwrap(),
                socket:  self.folder.path().join(SOCKET),
            }
        }

        fn conversation(&self) -> Conversation {
            let projects = TempDir::new()
                .context("create the empty projects folder")
                .unwrap();
            Conversation::in_folders(
                self.folder.path(),
                projects.path(),
                SESSION,
                tests::ample().deadline,
            )
        }

        fn find(&self) -> Result<LiveSession, SessionError> { self.find_with(&mut tests::ample()) }

        fn find_with(&self, budget: &mut Budget) -> Result<LiveSession, SessionError> {
            find(self.folder.path(), SESSION, &self.largest_search, budget)
        }
    }

    #[test]
    fn the_running_process_of_the_conversation_is_found() {
        let fixture = Fixture::new();
        fixture.write_record(RECORD, &json!({}));
        assert_eq!(fixture.conversation(), Conversation::Exists);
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
        for (changes, expected) in [
            (json!({ "sessionId": OTHER_SESSION }), Conversation::Absent),
            (json!({ "procStart": "1" }), Conversation::Exists),
            (json!({ "messagingSocketPath": null }), Conversation::Exists),
            (
                json!({ "messagingSocketPath": SOCKET }),
                Conversation::Exists,
            ),
            (json!({ "messagingSocketPath": "/" }), Conversation::Exists),
        ] {
            let fixture = Fixture::new();
            fixture.write_record(RECORD, &changes);
            assert_eq!(fixture.conversation(), expected);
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
            assert_eq!(fixture.conversation(), Conversation::Incomplete);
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
    fn the_search_reads_records_up_to_its_byte_limit() {
        let fixture = Fixture::new();
        // The spaces do not change the value of a record.
        let largest =
            |changes: &Value| format!("{:<1$}", fixture.record(changes), RECORD_LIMITS.bytes);
        let bytes = RECORD_LIMITS.bytes as u64;
        let records = MAX_SEARCH_BYTES / bytes;
        assert_eq!(records * bytes, MAX_SEARCH_BYTES);
        fixture.write(RECORD, &largest(&json!({})));
        for number in 1..records {
            fixture.write(
                &format!("a{number}.json"),
                &largest(&json!({ "sessionId": OTHER_SESSION })),
            );
        }
        assert_eq!(fixture.find().unwrap(), fixture.live());
        let at_limit = SessionRecords::NearLimit {
            bytes: MAX_SEARCH_BYTES,
            limit: MAX_SEARCH_BYTES,
        };
        assert_eq!(fixture.largest_search.take(), at_limit);

        fixture.write("b.json", " ");
        let mut budget = tests::ample();
        assert!(matches!(
            fixture.find_with(&mut budget),
            Err(SessionError::TooManyBytes)
        ));
        assert_eq!(budget.reads.used(), MAX_SEARCH_BYTES + 1);
        let above_limit = SessionRecords::AboveLimit {
            limit: MAX_SEARCH_BYTES,
        };
        assert_eq!(fixture.largest_search.take(), above_limit);

        // Here the attempt has no more bytes, so the limit of the search is not the cause.
        budget.reads = ReadAllowance::new(MAX_SEARCH_BYTES);
        assert!(matches!(
            fixture.find_with(&mut budget),
            Err(SessionError::Stopped(ReadError::Allowance(_)))
        ));
        assert_eq!(budget.reads.remaining(), 0);
        assert_eq!(fixture.largest_search.take(), SessionRecords::NotSearched);
    }

    #[test]
    fn the_largest_search_of_a_delivery_gives_the_size_of_the_records() {
        let largest_search = LargestSearch::default();
        let near = SessionRecords::NearLimit {
            bytes: NEAR_LIMIT_BYTES + 1,
            limit: MAX_SEARCH_BYTES,
        };
        for (searches, expected) in [
            ([0, NEAR_LIMIT_BYTES], SessionRecords::Small),
            ([NEAR_LIMIT_BYTES + 1, 0], near),
        ] {
            for bytes in searches {
                largest_search.record(bytes);
            }
            assert_eq!(largest_search.take(), expected);
            assert_eq!(largest_search.take(), SessionRecords::NotSearched);
        }
    }

    #[test]
    fn the_socket_of_the_courier_comes_only_from_the_record_of_its_process() {
        let fixture = Fixture::new();
        let LiveSession {
            process: ProcessIdentity { pid, start },
            socket,
        } = fixture.live();
        let file = format!("{pid}.{RECORD_EXTENSION}");
        let endpoint = Endpoint {
            session: NativeId::Claude(SESSION.to_owned()),
            pid,
            start,
            wake_socket: PathBuf::new(),
        };
        let mut budget = tests::ample();
        let mut read = || courier_socket(fixture.folder.path(), &endpoint, &mut budget);

        // This record has the same process and conversation, but not the name of the process.
        fixture.write_record("a.json", &json!({}));
        assert!(matches!(read(), Err(SessionError::NotLive)));
        for changes in [
            json!({ "pid": 1 }),
            json!({ "sessionId": OTHER_SESSION }),
            json!({ "procStart": "1" }),
            json!({ "messagingSocketPath": null }),
        ] {
            fixture.write_record(&file, &changes);
            assert!(matches!(read(), Err(SessionError::NotLive)), "{changes}");
        }
        fixture.write_record(&file, &json!({ "messagingSocketPath": 5 }));
        assert!(matches!(
            read(),
            Err(SessionError::Unreadable(RecordError::Socket))
        ));

        fixture.write_record(&file, &json!({}));
        assert_eq!(read().unwrap(), socket);
        let before = budget.reads.used();
        courier_socket(fixture.folder.path(), &endpoint, &mut budget).unwrap();
        assert_eq!(
            budget.reads.used() - before,
            fixture.record(&json!({})).len() as u64
        );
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
        assert_eq!(fixture.conversation(), Conversation::Incomplete);
    }
}
