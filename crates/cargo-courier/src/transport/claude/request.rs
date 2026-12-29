//! The one pending request of a sender and the two calls that it answers.

use std::fs;
use std::io::Error;
use std::io::Result as IoResult;
use std::os::unix::net::UnixListener;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use rustix::event::PollFd;
use rustix::event::PollFlags;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Error as SerdeError;

use super::constants::CONFLICT;
use super::constants::DELIVER_SOCKET;
use super::constants::GET_REQUEST;
use super::constants::NOT_FOUND;
use super::constants::OK;
use super::constants::POST_VERIFY;
use super::constants::PROTOCOL_VERSION;
use super::constants::REMOVAL_LIMIT;
use super::constants::REQUEST_FILES;
use super::constants::REQUEST_SOCKET;
use super::constants::SUMMARY_CHARACTERS;
use super::constants::UDS_PREFIX;
use super::constants::VERIFY_LIMITS;
use super::courier_end::CourierEnd;
use super::courier_end::WaitError;
use super::endpoint::Endpoint;
use super::held_folder::HeldFolder;
use super::held_folder::HoldError;
use super::http;
use super::http::HttpMessage;
use super::http::IncomingMessage;
use super::http::ParsedMessage;
use super::peer::PeerError;
use super::peer::Program;
use crate::bounded::json_shape;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::identity::NativeId;
use crate::process;
use crate::process::ProcessError;
use crate::stream;
use crate::stream::TimedStream;
use crate::transport::Submission;

/// The path of the folder with the two sockets of one request. The path is short, because the
/// system limits the path of a socket.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct SendFolder(PathBuf);

impl SendFolder {
    pub(super) fn new(run_root: &Path, delivery: DeliveryId) -> Self {
        Self(run_root.join(delivery.compact()))
    }

    /// The folder that can hold `socket`. The caller compares the path of the socket.
    pub(super) fn around(run_root: &Path, socket: &Path) -> Option<Self> {
        let name = socket.parent()?.file_name()?.to_str()?;
        DeliveryId::from_compact(name).map(|delivery| Self::new(run_root, delivery))
    }

    /// Removes the folder of each sender that ended without its own removal. A folder that stays
    /// does not stop the removal of the others, and the last error is the result.
    pub(super) fn remove_left(run_root: &Path) -> Result<(), Error> {
        let mut result = Ok(());
        for entry in fs::read_dir(run_root)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(delivery) = name.to_str().and_then(DeliveryId::from_compact) else {
                continue;
            };
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let folder = Self::new(run_root, delivery);
            if let Err(HoldError::Io(error)) = HeldFolder::remove_left(folder.0, &REQUEST_FILES) {
                result = Err(error);
            }
        }
        result
    }

    /// Whether `address` is a path below the folder of the sockets.
    pub(super) fn covers(run_root: &Path, address: &str) -> bool {
        address
            .strip_prefix(UDS_PREFIX)
            .is_some_and(|path| Path::new(path).starts_with(run_root))
    }

    /// The folder of the request with this address.
    pub(super) fn at_address(run_root: &Path, address: &str) -> Option<Self> {
        let socket = Path::new(address.strip_prefix(UDS_PREFIX)?);
        Self::around(run_root, socket).filter(|folder| folder.address() == address)
    }

    /// The recipient address of the tool call that carries the request.
    pub(super) fn address(&self) -> String {
        format!("{UDS_PREFIX}{}", self.deliver_socket().display())
    }

    pub(super) fn request_socket(&self) -> PathBuf { self.0.join(REQUEST_SOCKET) }

    fn deliver_socket(&self) -> PathBuf { self.0.join(DELIVER_SOCKET) }
}

/// The tool call that the hook check asks about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ToolCallFacts {
    /// The conversation of the Courier.
    pub(super) session:       NativeId,
    pub(super) to:            String,
    #[serde(rename = "message_sha256")]
    pub(super) checksum:      Checksum,
    pub(super) message_bytes: usize,
}

/// The answer to a tool call.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub(super) enum Decision {
    Allow,
    Deny { reason: String },
}

/// The reply to `GET /request`.
#[derive(Serialize)]
struct RequestBody<'request> {
    #[serde(rename = "v")]
    version:  u64,
    delivery: DeliveryId,
    to:       &'request str,
    message:  &'request str,
    summary:  String,
}

/// The state of a thing that the sender gives one time: the text of the request or the approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Single {
    Open,
    Used,
}

impl Single {
    /// Gives the state before this use.
    const fn take(&mut self) -> Self { std::mem::replace(self, Self::Used) }
}

/// The process that calls the sender.
#[derive(Clone, Copy)]
enum Caller {
    Courier,
    HookCheck,
}

/// A call whose message can still be incomplete.
struct Call {
    stream:  UnixStream,
    caller:  Caller,
    message: IncomingMessage,
}

/// An accepted connection of a permitted caller.
enum Connection {
    Call(Call),
    /// The Courier delivers the request on this connection.
    Delivery(UnixStream),
}

impl Connection {
    const fn stream(&self) -> &UnixStream {
        match self {
            Self::Call(call) => &call.stream,
            Self::Delivery(stream) => stream,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum RequestError {
    #[error(transparent)]
    Process(#[from] ProcessError),
    #[error("another sender holds the folder of this request")]
    Held,
    #[error("the sockets of the request")]
    Io(#[from] Error),
}

impl From<HoldError> for RequestError {
    fn from(error: HoldError) -> Self {
        match error {
            HoldError::Held => Self::Held,
            HoldError::Io(error) => error.into(),
        }
    }
}

/// One request that exists only in the memory of the sender.
pub(super) struct PendingRequest<'request> {
    folder:        SendFolder,
    /// The drop removes the sockets.
    _held:         HeldFolder,
    /// Answers `GET /request` and `POST /verify`.
    calls:         UnixListener,
    /// Takes the native request of the Courier.
    deliveries:    UnixListener,
    /// The accepted connections that gave no complete message yet.
    waiting:       Vec<Connection>,
    courier:       &'request Endpoint,
    program:       Program,
    submission:    &'request Submission,
    approved_call: ToolCallFacts,
    body:          Single,
    approval:      Single,
}

impl<'request> PendingRequest<'request> {
    pub(super) fn open(
        run_root: &Path,
        courier: &'request Endpoint,
        submission: &'request Submission,
    ) -> Result<Self, RequestError> {
        Self::open_within(run_root, courier, submission, REMOVAL_LIMIT)
    }

    fn open_within(
        run_root: &Path,
        courier: &'request Endpoint,
        submission: &'request Submission,
        wait: Duration,
    ) -> Result<Self, RequestError> {
        let program = Program::current()?;
        let folder = SendFolder::new(run_root, submission.delivery);
        let held = HeldFolder::take_within(run_root, &folder.0, &REQUEST_FILES, wait)?;
        let calls = stream::listen(&folder.request_socket())?;
        let deliveries = stream::listen(&folder.deliver_socket())?;
        Ok(Self {
            approved_call: ToolCallFacts {
                session:       courier.session.clone(),
                to:            folder.address(),
                checksum:      submission.checksum.clone(),
                message_bytes: submission.text.len(),
            },
            folder,
            _held: held,
            calls,
            deliveries,
            waiting: Vec::new(),
            courier,
            program,
            submission,
            body: Single::Open,
            approval: Single::Open,
        })
    }

    pub(super) fn socket(&self) -> PathBuf { self.folder.request_socket() }

    /// Answers the calls until the Courier starts to deliver the request. A connection that sends
    /// nothing does not stop another one, and the end of the Courier ends the wait.
    pub(super) fn serve(&mut self, budget: &mut Budget) -> Result<UnixStream, WaitError> {
        let end = CourierEnd::watch(self.courier, budget)?;
        loop {
            if let Some(stream) = self.next_delivery(&end, budget)? {
                return Ok(stream);
            }
        }
    }

    /// Whether a hook check got the one approval.
    pub(super) fn is_approved(&self) -> bool { self.approval == Single::Used }

    /// Waits one time and does the work of one connection. It gives a delivery that has bytes or
    /// that closed.
    fn next_delivery(
        &mut self,
        end: &CourierEnd,
        budget: &mut Budget,
    ) -> Result<Option<UnixStream>, WaitError> {
        let mut sockets = vec![
            PollFd::new(&self.calls, PollFlags::IN),
            PollFd::new(&self.deliveries, PollFlags::IN),
        ];
        let listeners = sockets.len();
        sockets.extend(
            self.waiting
                .iter()
                .map(|connection| PollFd::new(connection.stream(), PollFlags::IN)),
        );
        end.wait(&mut sockets, budget)?;
        let ready = sockets
            .iter()
            .skip(listeners)
            .position(|socket| !socket.revents().is_empty());
        if let Some(index) = ready {
            let connection = self.waiting.remove(index);
            return Ok(self.advance(connection, budget));
        }
        self.accept(budget)?;
        Ok(None)
    }

    /// Accepts one connection of each socket. A connection of another process is closed.
    fn accept(&mut self, budget: &mut Budget) -> IoResult<()> {
        if let Some(stream) = stream::accept(&self.calls)?
            && let Ok(caller) = self.caller(&stream, budget)
        {
            self.waiting.push(Connection::Call(Call {
                stream,
                caller,
                message: IncomingMessage::default(),
            }));
        }
        if let Some(stream) = stream::accept(&self.deliveries)?
            && matches!(self.caller(&stream, budget), Ok(Caller::Courier))
        {
            self.waiting.push(Connection::Delivery(stream));
        }
        Ok(())
    }

    /// Reads the part of a call that arrived and answers a complete call. A delivery is the result.
    fn advance(&mut self, connection: Connection, budget: &mut Budget) -> Option<UnixStream> {
        let mut call = match connection {
            Connection::Call(call) => call,
            Connection::Delivery(stream) => return Some(stream),
        };
        let timed = TimedStream::new(&call.stream, budget.deadline);
        match call.message.read_from(timed, &mut budget.reads) {
            Ok(ParsedMessage::Incomplete) => self.waiting.push(Connection::Call(call)),
            Ok(ParsedMessage::Complete(message)) => {
                // A failed write concerns only this call.
                let _ = self.answer(&call, &message, budget.deadline);
            },
            // A call that fails gets no reply, and the request stays open for the next call.
            Err(_) => {},
        }
        None
    }

    fn answer(&mut self, call: &Call, message: &HttpMessage, deadline: Deadline) -> IoResult<()> {
        let (status, body) = match (call.caller, message.start_line.as_str()) {
            (Caller::Courier, GET_REQUEST) => match self.body.take() {
                Single::Open => (OK, self.body()?),
                Single::Used => (CONFLICT, Vec::new()),
            },
            (Caller::HookCheck, POST_VERIFY) => {
                (OK, serde_json::to_vec(&self.decide(&message.body))?)
            },
            _ => (NOT_FOUND, Vec::new()),
        };
        http::write(&call.stream, status, &body, deadline)
    }

    fn body(&self) -> Result<Vec<u8>, SerdeError> {
        let text = &self.submission.text;
        serde_json::to_vec(&RequestBody {
            version:  PROTOCOL_VERSION,
            delivery: self.submission.delivery,
            to:       &self.approved_call.to,
            message:  text,
            summary:  text
                .lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(SUMMARY_CHARACTERS)
                .collect(),
        })
    }

    fn decide(&mut self, facts: &[u8]) -> Decision {
        let reason = match json_shape::parse::<ToolCallFacts>(facts, VERIFY_LIMITS) {
            Err(error) => error.to_string(),
            Ok(call) if call != self.approved_call => {
                "the tool call is not the pending request".to_owned()
            },
            Ok(_) => match self.approval.take() {
                Single::Open => return Decision::Allow,
                Single::Used => "the pending request already has its approval".to_owned(),
            },
        };
        Decision::Deny { reason }
    }

    fn caller(&self, stream: &UnixStream, budget: &mut Budget) -> Result<Caller, PeerError> {
        if process::peer(stream)? == self.courier.pid {
            self.courier.require_live(budget)?;
            return Ok(Caller::Courier);
        }
        let pid = self.program.require(stream)?;
        self.courier.require_descendant(pid, budget)?;
        Ok(Caller::HookCheck)
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::io::Read;
    use std::io::Write;
    use std::os::unix::fs as unix_fs;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::os::unix::net::UnixStream;
    use std::os::unix::process as unix_process;
    use std::path::Path;
    use std::path::PathBuf;
    use std::process::Command;
    use std::process::Stdio;
    use std::time::Duration;

    use serde_json::Value;
    use serde_json::json;
    use tempfile::TempDir;

    use super::CONFLICT;
    use super::CourierEnd;
    use super::DELIVER_SOCKET;
    use super::Decision;
    use super::Endpoint;
    use super::GET_REQUEST;
    use super::HttpMessage;
    use super::NOT_FOUND;
    use super::OK;
    use super::POST_VERIFY;
    use super::PROTOCOL_VERSION;
    use super::PeerError;
    use super::PendingRequest;
    use super::REQUEST_SOCKET;
    use super::RequestError;
    use super::SendFolder;
    use super::UDS_PREFIX;
    use super::WaitError;
    use super::http;
    use crate::budget::Budget;
    use crate::budget::Deadline;
    use crate::budget::ReadAllowance;
    use crate::budget::tests;
    use crate::constants::CONVERSATION_LENGTH;
    use crate::constants::MACOS_SOCKET_PATH_BYTES;
    use crate::constants::PRIVATE_FOLDER_MODE;
    use crate::constants::SHUTDOWN_HEADROOM;
    use crate::identity::DeliveryId;
    use crate::identity::NativeId;
    use crate::process;
    use crate::process::Pid;
    use crate::shared_fixture;
    use crate::stream;
    use crate::transport::Submission;
    use crate::transport::claude::constants::CONTENT_LENGTH;
    use crate::transport::claude::constants::MESSAGE_BYTES;
    use crate::transport::claude::constants::WAKE_SOCKET;
    use crate::transport::claude::endpoint;
    use crate::transport::claude::fixture;
    use crate::transport::claude::fixture::OwnedChild;
    use crate::transport::claude::fixture::Peer;
    use crate::transport::claude::http::HttpError;

    const FIRST_BYTE: &[u8; 1] = b"a";
    const FIRST_LINE: &str = "first line";
    /// The folder of the sockets of a macOS user with a long name.
    const MACOS_RUN_ROOT: &str = "/Users/long-name-of/.local/state/cargo-courier/run";
    /// The bytes that stay free in each socket path on macOS.
    const MACOS_SPARE_BYTES: usize = 16;
    /// The name of a file or a folder that is not from a sender.
    const OTHER_NAME: &str = "other";
    const RUN_ROOT: &str = "/run/courier";
    const SESSION: &str = "session:c-1";
    const TEXT: &str = "first line\nsecond line";

    /// A request for a Courier with the process `pid`.
    struct Fixture {
        folder:     TempDir,
        courier:    Endpoint,
        submission: Submission,
    }

    impl Fixture {
        fn new(pid: u32) -> Self {
            let pid = Pid::from(pid);
            Self {
                folder:     fixture::short_folder(),
                courier:    Endpoint {
                    session: NativeId::try_from(SESSION).unwrap(),
                    pid,
                    start: process::process_start(pid, &mut tests::ample()).unwrap(),
                    wake_socket: PathBuf::new(),
                },
                submission: Submission::of(TEXT),
            }
        }

        /// This process calls as the Courier.
        fn called_by_courier() -> Self { Self::new(std::process::id()) }

        /// This process calls as the hook check of its parent.
        fn called_by_hook_check() -> Self { Self::new(unix_process::parent_id()) }

        fn open(&self) -> PendingRequest<'_> {
            PendingRequest::open(self.folder.path(), &self.courier, &self.submission).unwrap()
        }

        /// The approved call with the values of `changes`.
        fn facts(&self, changes: &Value) -> Vec<u8> {
            let facts = json!({
                "session": SESSION,
                "to": SendFolder::new(self.folder.path(), self.submission.delivery).address(),
                "message_sha256": self.submission.checksum,
                "message_bytes": TEXT.len(),
            });
            shared_fixture::changed(facts, changes)
                .to_string()
                .into_bytes()
        }
    }

    /// Does the work of each accepted call.
    fn finish_calls(request: &mut PendingRequest<'_>, budget: &mut Budget) {
        while !request.waiting.is_empty() {
            let connection = request.waiting.remove(0);
            assert!(request.advance(connection, budget).is_none());
        }
    }

    /// Makes all `calls` before the first answer.
    fn answers(
        request: &mut PendingRequest<'_>,
        calls: &[(&str, &[u8])],
    ) -> Vec<Result<HttpMessage, HttpError>> {
        let mut budget = tests::ample();
        let callers: Vec<_> = calls
            .iter()
            .map(|(start_line, body)| {
                let caller = stream::connect(&request.socket()).unwrap();
                http::write(&caller, start_line, body, budget.deadline).unwrap();
                caller
            })
            .collect();
        for _ in calls {
            request.accept(&mut budget).unwrap();
        }
        finish_calls(request, &mut budget);
        callers
            .iter()
            .map(|caller| HttpMessage::read(caller, &mut budget))
            .collect()
    }

    /// Connects as the Courier and sends the first byte of a delivery.
    fn start_delivery(request: &PendingRequest<'_>) -> UnixStream {
        let mut stream = stream::connect(&request.folder.deliver_socket()).unwrap();
        stream.write_all(FIRST_BYTE).unwrap();
        stream
    }

    fn decision(answer: Result<HttpMessage, HttpError>) -> Decision {
        let answer = answer.unwrap();
        assert_eq!(answer.start_line, OK);
        serde_json::from_slice(&answer.body).unwrap()
    }

    #[test]
    fn eight_matching_calls_get_one_approval() {
        let fixture = Fixture::called_by_hook_check();
        let mut request = fixture.open();
        let facts = fixture.facts(&json!({}));
        let allowed = answers(&mut request, &[(POST_VERIFY, facts.as_slice()); 8])
            .into_iter()
            .map(decision)
            .filter(|decision| *decision == Decision::Allow)
            .count();
        assert_eq!(allowed, 1);
        assert!(request.is_approved());
    }

    #[test]
    fn a_call_that_differs_is_denied_and_leaves_the_approval() {
        let fixture = Fixture::called_by_hook_check();
        let mut request = fixture.open();
        for changes in [
            json!({ "session": "session:c-2" }),
            json!({ "to": SendFolder::new(fixture.folder.path(), DeliveryId::new()).address() }),
            json!({ "message_sha256": Submission::of("other").checksum }),
            json!({ "message_bytes": TEXT.len() + 1 }),
            json!({ "message_bytes": null }),
            json!({ "other": 1 }),
        ] {
            let answer =
                answers(&mut request, &[(POST_VERIFY, &fixture.facts(&changes))]).remove(0);
            assert!(
                matches!(decision(answer), Decision::Deny { .. }),
                "{changes}"
            );
            assert!(!request.is_approved());
        }
        let answer = answers(&mut request, &[(POST_VERIFY, &fixture.facts(&json!({})))]).remove(0);
        assert_eq!(decision(answer), Decision::Allow);
    }

    #[test]
    fn the_courier_reads_the_request_one_time() {
        let fixture = Fixture::called_by_courier();
        let mut request = fixture.open();
        let mut answers = answers(&mut request, &[(GET_REQUEST, b""), (GET_REQUEST, b"")])
            .into_iter()
            .map(Result::unwrap);
        let first = answers.next().unwrap();
        assert_eq!(first.start_line, OK);
        let folder = SendFolder::new(fixture.folder.path(), fixture.submission.delivery);
        assert_eq!(
            serde_json::from_slice::<Value>(&first.body).unwrap(),
            json!({
                "v": PROTOCOL_VERSION,
                "delivery": fixture.submission.delivery.to_string(),
                "to": folder.address(),
                "message": TEXT,
                "summary": FIRST_LINE,
            })
        );
        assert_eq!(answers.next().unwrap().start_line, CONFLICT);
    }

    #[test]
    fn each_caller_has_its_own_call() {
        let hook_check = Fixture::called_by_hook_check();
        let courier = Fixture::called_by_courier();
        for (fixture, start_line) in [
            (&hook_check, GET_REQUEST),
            (&courier, POST_VERIFY),
            (&courier, "GET / HTTP/1.1"),
        ] {
            let mut request = fixture.open();
            let facts = fixture.facts(&json!({}));
            let answer = answers(&mut request, &[(start_line, &facts)]).remove(0);
            assert_eq!(answer.unwrap().start_line, NOT_FOUND, "{start_line}");
            assert!(!request.is_approved());
        }
    }

    #[test]
    fn a_large_call_gets_no_answer() {
        let fixture = Fixture::called_by_hook_check();
        let mut request = fixture.open();
        // The approved call has spaces after it. Its body is in the limit, but not with its head.
        let mut facts = fixture.facts(&json!({}));
        facts.resize(MESSAGE_BYTES, b' ');
        let mut call =
            format!("{POST_VERIFY}\r\n{CONTENT_LENGTH}: {MESSAGE_BYTES}\r\n\r\n").into_bytes();
        call.extend(facts);
        let caller = UnixStream::connect(request.socket()).unwrap();
        let caller = Peer::start(caller, move |mut stream| {
            let mut reply = Vec::new();
            // The sender can close the connection before the end of the call.
            let _ = stream.write_all(&call);
            let _ = stream.read_to_end(&mut reply);
            reply
        });
        let mut budget = tests::ample();
        request.accept(&mut budget).unwrap();
        finish_calls(&mut request, &mut budget);
        assert_eq!(caller.join(), b"");
        assert!(!request.is_approved());
    }

    /// A process that is not a parent of this one.
    fn stranger() -> OwnedChild {
        OwnedChild(
            Command::new("cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }

    #[test]
    fn a_process_of_another_courier_gets_no_answer() {
        let stranger = stranger();
        let other = Fixture::new(stranger.0.id());
        let mut replaced = Fixture::called_by_courier();
        replaced.courier.start = serde_json::from_value(json!("1")).unwrap();
        for fixture in [&other, &replaced] {
            let mut request = fixture.open();
            let facts = fixture.facts(&json!({}));
            for answer in answers(&mut request, &[(GET_REQUEST, b""), (POST_VERIFY, &facts)]) {
                assert!(answer.is_err(), "{answer:?}");
            }
        }
    }

    #[test]
    fn only_the_courier_delivers_the_request() {
        let hook_check = Fixture::called_by_hook_check();
        let mut request = hook_check.open();
        let _caller = stream::connect(&request.folder.deliver_socket()).unwrap();
        request.accept(&mut tests::ample()).unwrap();
        assert!(request.waiting.is_empty());

        let courier = Fixture::called_by_courier();
        let mut request = courier.open();
        let _caller = start_delivery(&request);
        assert!(request.serve(&mut tests::ample()).is_ok());
    }

    #[test]
    fn the_end_of_the_budget_is_not_the_end_of_the_courier() {
        let fixture = Fixture::called_by_courier();
        let mut request = fixture.open();
        let end = CourierEnd::watch(&fixture.courier, &mut tests::ample()).unwrap();
        let mut late = tests::ample();
        late.deadline = Deadline::after(Duration::ZERO);
        assert!(matches!(
            request.next_delivery(&end, &mut late),
            Err(WaitError::Io(_))
        ));
        assert!(matches!(request.serve(&mut late), Err(WaitError::Io(_))));

        let mut short = tests::ample();
        let time = 2 * SHUTDOWN_HEADROOM;
        short.deadline = tests::controlled(time);
        let result = tests::after_wait(short.deadline, time, || request.serve(&mut short));
        assert!(matches!(result, Err(WaitError::Io(_))));

        let mut without_reads = tests::ample();
        without_reads.reads = ReadAllowance::new(0);
        assert!(matches!(
            request.serve(&mut without_reads),
            Err(WaitError::Io(_))
        ));
    }

    #[test]
    fn a_connection_that_sends_nothing_does_not_stop_another() {
        let fixture = Fixture::called_by_courier();
        let mut request = fixture.open();
        let mut budget = tests::ample();
        let _silent_call = stream::connect(&request.socket()).unwrap();
        let _silent_delivery = stream::connect(&request.folder.deliver_socket()).unwrap();
        let caller = stream::connect(&request.socket()).unwrap();
        http::write(&caller, GET_REQUEST, b"", budget.deadline).unwrap();
        let _delivery = start_delivery(&request);

        let mut served = request.serve(&mut budget).unwrap();
        let mut byte = [0];
        served.read_exact(&mut byte).unwrap();
        assert_eq!(&byte, FIRST_BYTE);
        let answer = HttpMessage::read(&caller, &mut budget).unwrap();
        assert_eq!(answer.start_line, OK);
    }

    #[test]
    fn the_end_of_the_courier_ends_the_wait() {
        let stranger = stranger();
        let fixture = Fixture::new(stranger.0.id());
        let mut request = fixture.open();
        let mut budget = tests::ample();
        let end = CourierEnd::watch(&fixture.courier, &mut budget).unwrap();
        drop(stranger);
        assert!(matches!(
            request.next_delivery(&end, &mut budget),
            Err(WaitError::Courier(PeerError::NoCourier))
        ));
        assert!(matches!(
            request.serve(&mut budget),
            Err(WaitError::Courier(PeerError::NoCourier))
        ));
    }

    #[test]
    fn the_folder_is_private_and_ends_with_the_request() {
        let fixture = Fixture::called_by_courier();
        let request = fixture.open();
        let folder = request.folder.0.clone();
        let mode = folder.metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, PRIVATE_FOLDER_MODE);
        drop(request);
        assert!(!folder.exists());
    }

    #[test]
    fn a_second_sender_does_not_stop_the_first() {
        let fixture = Fixture::called_by_courier();
        let mut request = fixture.open();
        let second = PendingRequest::open_within(
            fixture.folder.path(),
            &fixture.courier,
            &fixture.submission,
            Duration::ZERO,
        );
        assert!(matches!(second, Err(RequestError::Held)));
        let answer = answers(&mut request, &[(GET_REQUEST, b"")]).remove(0);
        assert_eq!(answer.unwrap().start_line, OK);
        let _caller = start_delivery(&request);
        assert!(request.serve(&mut tests::ample()).is_ok());
    }

    #[test]
    fn the_folder_of_a_sender_that_ended_is_used_again() {
        let fixture = Fixture::called_by_courier();
        let folder = SendFolder::new(fixture.folder.path(), fixture.submission.delivery);
        fs::create_dir(&folder.0).unwrap();
        for socket in [folder.request_socket(), folder.deliver_socket()] {
            drop(UnixListener::bind(socket).unwrap());
        }
        let mut request = fixture.open();
        let answer = answers(&mut request, &[(GET_REQUEST, b"")]).remove(0);
        assert_eq!(answer.unwrap().start_line, OK);
    }

    #[test]
    fn only_the_folders_of_ended_senders_are_removed() {
        let fixture = Fixture::called_by_courier();
        let run_root = fixture.folder.path();
        let request = fixture.open();
        let new_folder = || {
            let folder = SendFolder::new(run_root, DeliveryId::new());
            fs::create_dir(&folder.0).unwrap();
            folder
        };
        let left = new_folder();
        for socket in [left.request_socket(), left.deliver_socket()] {
            drop(UnixListener::bind(socket).unwrap());
        }
        let empty = new_folder();
        let other_file = new_folder().0.join(OTHER_NAME);
        fs::write(&other_file, "").unwrap();
        let other_folder = run_root.join(OTHER_NAME);
        fs::create_dir(&other_folder).unwrap();
        let linked_file = other_folder.join(REQUEST_SOCKET);
        fs::write(&linked_file, "").unwrap();
        let link = SendFolder::new(run_root, DeliveryId::new());
        unix_fs::symlink(&other_folder, &link.0).unwrap();

        SendFolder::remove_left(run_root).unwrap();
        assert!(!left.0.exists());
        assert!(!empty.0.exists());
        for path in [
            &request.folder.request_socket(),
            &request.folder.deliver_socket(),
            &other_file,
            &linked_file,
            &link.0,
        ] {
            assert!(path.exists(), "{}", path.display());
        }
    }

    #[test]
    fn each_socket_path_has_spare_bytes_on_macos() {
        let run_root = Path::new(MACOS_RUN_ROOT);
        let folder = SendFolder::new(run_root, DeliveryId::new());
        let session = NativeId::Claude("a".repeat(CONVERSATION_LENGTH));
        for path in [
            folder.request_socket(),
            folder.deliver_socket(),
            endpoint::folder(run_root, &session).join(WAKE_SOCKET),
        ] {
            let bytes = path.as_os_str().len();
            assert!(
                bytes + MACOS_SPARE_BYTES <= MACOS_SOCKET_PATH_BYTES,
                "{} has {bytes} bytes",
                path.display()
            );
        }
    }

    #[test]
    fn only_the_exact_address_names_a_request() {
        let root = Path::new(RUN_ROOT);
        let delivery = DeliveryId::new();
        let folder = SendFolder::new(root, delivery);
        let address = folder.address();
        assert_eq!(SendFolder::at_address(root, &address), Some(folder));
        for address in [
            address.replace(&format!("/{DELIVER_SOCKET}"), &format!("/{REQUEST_SOCKET}")),
            address.replace(RUN_ROOT, "/run/other"),
            address.replace(RUN_ROOT, &format!("{RUN_ROOT}/../courier")),
            format!("{UDS_PREFIX}{RUN_ROOT}/{delivery}/{DELIVER_SOCKET}"),
            format!("{UDS_PREFIX}{RUN_ROOT}/one/{DELIVER_SOCKET}"),
        ] {
            assert_eq!(SendFolder::at_address(root, &address), None, "{address}");
        }
    }
}
