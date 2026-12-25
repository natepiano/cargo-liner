//! The route through the Courier.

use std::io::Error;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

use super::approved_delivery::ApprovedDelivery;
use super::endpoint::Endpoint;
use super::endpoint::EndpointError;
use super::live_session;
use super::live_session::SessionError;
use super::peer::PeerError;
use super::receipt;
use super::request::PendingRequest;
use crate::bounded::file_tail::Cursor;
use crate::budget::Budget;
use crate::config::Settings;
use crate::constants;
use crate::constants::HomeError;
use crate::identity::NativeId;
use crate::process::ProcessError;
use crate::routing;
use crate::routing::Duty;
use crate::routing::DutyHolder;
use crate::routing::RoutingError;
use crate::transport;
use crate::transport::Destination;
use crate::transport::PreWrite;
use crate::transport::ProvenRoute;
use crate::transport::ReceiptCheck;
use crate::transport::RejectionReason;
use crate::transport::RouteError;
use crate::transport::StopReason;
use crate::transport::Submission;
use crate::transport::SubmitResult;
use crate::transport::Transport;

/// The route through the Courier, the Claude session that holds the duty `claude-delivery`.
pub(in crate::transport) struct ClaudeTransport<'settings> {
    settings:    &'settings Settings,
    /// The folder of the sockets.
    run_root:    PathBuf,
    /// The folder of the Claude session records.
    sessions:    PathBuf,
    /// The staff record.
    staff:       PathBuf,
    /// The folder with the transcripts of each project.
    transcripts: PathBuf,
}

impl<'settings> ClaudeTransport<'settings> {
    pub(in crate::transport) fn new(settings: &'settings Settings) -> Result<Self, HomeError> {
        Ok(Self {
            settings,
            run_root: constants::run_root()?,
            sessions: constants::session_records()?,
            staff: constants::staff_record()?,
            transcripts: constants::transcripts()?,
        })
    }

    /// The Courier that has the duty now.
    fn courier(&self, budget: &mut Budget) -> Result<DutyHolder, RoutingError> {
        routing::duty_holder(Duty::ClaudeDelivery, &self.staff, self.settings, budget)
    }

    /// Gets the request of the Courier for `submission` and forwards it one time.
    fn deliver(
        &self,
        route: &ClaudeRoute,
        submission: &Submission,
        before_write: &dyn Fn() -> PreWrite,
        budget: &mut Budget,
    ) -> Result<SubmitResult, RejectionReason> {
        let endpoint =
            Endpoint::of_holder(&self.run_root, &route.courier, budget).map_err(nothing_written)?;
        let mut request =
            PendingRequest::open(&self.run_root, &endpoint, submission).map_err(nothing_written)?;
        endpoint
            .wake(request.socket(), budget)
            .map_err(no_request)?;
        let delivery = ApprovedDelivery::receive(&mut request, &submission.text, budget)
            .map_err(no_request)?;

        let recipient = live_session::find(&self.sessions, &route.session.0, budget)
            .map_err(nothing_written)?;
        // The duty can move to another Courier while the request waits.
        if self.courier(budget).map_err(nothing_written)? != route.courier {
            return Err(nothing_written(EndpointError::OtherCourier));
        }
        Ok(delivery.forward(&recipient, before_write, budget))
    }
}

impl Transport for ClaudeTransport<'_> {
    fn prove(
        &self,
        recipient: &Destination,
        budget: &mut Budget,
    ) -> Result<ProvenRoute, RouteError> {
        let session = ClaudeSession::try_from(recipient.native_id.clone())?;
        let courier = self.courier(budget)?;
        let this = self.settings.machines.this.as_ref();
        if *this.ok_or(RouteError::ThisMachine)? != courier.machine {
            return Err(RouteError::NoCourier);
        }
        Endpoint::require_usable(&self.run_root, &courier.session, budget)?;
        live_session::find(&self.sessions, &session.0, budget)?;
        let cursor = receipt::transcript_end(&self.transcripts, &session.0, budget)?;
        Ok(ProvenRoute::Claude(ClaudeRoute {
            session,
            courier,
            cursor,
        }))
    }

    fn submit(
        &self,
        route: &ProvenRoute,
        submission: &Submission,
        before_write: &dyn Fn() -> PreWrite,
        budget: &mut Budget,
    ) -> SubmitResult {
        let ProvenRoute::Claude(route) = route else {
            return SubmitResult::Rejected(nothing_written(RouteError::WrongFamily));
        };
        self.deliver(route, submission, before_write, budget)
            .unwrap_or_else(SubmitResult::Rejected)
    }

    fn check(
        &self,
        route: &mut ProvenRoute,
        submission: &Submission,
        budget: &mut Budget,
    ) -> ReceiptCheck {
        let ProvenRoute::Claude(route) = route else {
            return ReceiptCheck::Stopped(StopReason::Unreadable);
        };
        let ClaudeRoute {
            session, cursor, ..
        } = route;
        receipt::check(cursor, &session.0, &submission.text, budget)
    }
}

/// The facts that `ClaudeTransport::prove` found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClaudeRoute {
    session: ClaudeSession,
    courier: DutyHolder,
    /// The place in the transcript where the next check starts.
    cursor:  Cursor,
}

/// The ID of a Claude conversation. A conversation of another family has no such value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "NativeId", into = "NativeId")]
struct ClaudeSession(String);

impl TryFrom<NativeId> for ClaudeSession {
    type Error = RouteError;

    fn try_from(native_id: NativeId) -> Result<Self, Self::Error> {
        match native_id {
            NativeId::Claude(session) => Ok(Self(session)),
            NativeId::Codex(_) => Err(RouteError::WrongFamily),
        }
    }
}

impl From<ClaudeSession> for NativeId {
    fn from(session: ClaudeSession) -> Self { Self::Claude(session.0) }
}

impl From<RoutingError> for RouteError {
    fn from(error: RoutingError) -> Self {
        match error {
            RoutingError::NoHolder(_)
            | RoutingError::ExitedHolder { .. }
            | RoutingError::NoSession(_) => Self::NoCourier,
            RoutingError::ThisMachine => Self::ThisMachine,
            RoutingError::Record(error) | RoutingError::Index(error) => error.into(),
            error => Self::Read(Error::other(error)),
        }
    }
}

impl From<EndpointError> for RouteError {
    fn from(error: EndpointError) -> Self {
        match error {
            EndpointError::Absent
            | EndpointError::NoListener
            | EndpointError::OtherConversation
            | EndpointError::OtherCourier
            | EndpointError::Peer(PeerError::NoCourier) => Self::StaleEndpoint,
            EndpointError::Read(error)
            | EndpointError::Peer(PeerError::Process(ProcessError::Budget {
                source: error, ..
            })) => error.into(),
            error => Self::Read(Error::other(error)),
        }
    }
}

impl From<SessionError> for RouteError {
    fn from(error: SessionError) -> Self {
        match error {
            SessionError::NotLive => Self::NotLive,
            SessionError::Stopped(error) => error.into(),
            error => Self::Read(Error::other(error)),
        }
    }
}

fn no_request(error: impl Into<anyhow::Error>) -> RejectionReason {
    RejectionReason::NoRequest(transport::cause(error))
}

fn nothing_written(error: impl Into<anyhow::Error>) -> RejectionReason {
    RejectionReason::NothingWritten(transport::cause(error))
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    //! The complete route through the commands `listen` and `hook-check`.
    //!
    //! This process is the sender, the Courier and the recipient, because each command accepts
    //! only a peer that runs the same program.

    use std::env;
    use std::ffi::OsString;
    use std::fs;
    use std::fs::OpenOptions;
    use std::io::BufRead;
    use std::io::BufReader;
    use std::io::ErrorKind;
    use std::io::Read;
    use std::io::Write;
    use std::iter;
    use std::net::Shutdown;
    use std::os::unix::net::UnixListener;
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::process;
    use std::process::ChildStdout;
    use std::process::Command;
    use std::process::ExitCode;
    use std::process::Stdio;
    use std::sync::Mutex;
    use std::thread;
    use std::time::Duration;

    use rustix::event::PollFd;
    use rustix::event::PollFlags;
    use serde_json::Deserializer;
    use serde_json::Value;
    use serde_json::json;
    use tempfile::TempDir;

    use super::ClaudeRoute;
    use super::ClaudeSession;
    use super::ClaudeTransport;
    use super::Destination;
    use super::Duty;
    use super::Endpoint;
    use super::NativeId;
    use super::PreWrite;
    use super::ProvenRoute;
    use super::ReceiptCheck;
    use super::RejectionReason;
    use super::RouteError;
    use super::Settings;
    use super::SubmitResult;
    use super::Transport;
    use super::receipt;
    use crate::budget::tests;
    use crate::cli;
    use crate::cli::arguments::Arguments;
    use crate::constants::PROGRAM;
    use crate::identity::DeliveryId;
    use crate::process as system_process;
    use crate::process::Pid;
    use crate::routing;
    use crate::shared_fixture;
    use crate::shared_fixture::LAPTOP;
    use crate::shared_fixture::SERVER;
    use crate::stream;
    use crate::stream::TimedStream;
    use crate::transport::ConversationOwner;
    use crate::transport::UncertainReason;
    use crate::transport::claude::body;
    use crate::transport::claude::constants::CONFLICT;
    use crate::transport::claude::constants::COURIER_FOLDER;
    use crate::transport::claude::constants::DELIVER_SOCKET;
    use crate::transport::claude::constants::ENDPOINT_FILE;
    use crate::transport::claude::constants::GET_REQUEST;
    use crate::transport::claude::constants::HOOK_EVENT;
    use crate::transport::claude::constants::OK;
    use crate::transport::claude::constants::RECORD_EXTENSION;
    use crate::transport::claude::constants::REPLY_BYTES;
    use crate::transport::claude::constants::REQUEST_SOCKET;
    use crate::transport::claude::constants::SEND_TOOL;
    use crate::transport::claude::constants::UDS_PREFIX;
    use crate::transport::claude::endpoint;
    use crate::transport::claude::fixture;
    use crate::transport::claude::fixture::OwnedChild;
    use crate::transport::claude::http;
    use crate::transport::claude::http::HttpMessage;
    use crate::transport::claude::request::SendFolder;

    /// The variable with the words of the command that `command_process` runs.
    const COMMAND: &str = "COURIER_TEST_COMMAND";
    const COMMAND_TEST: &str = "transport::claude::claude_transport::tests::command_process";
    const COURIER: &str = "c-courier";
    /// The first line of `TEXT`.
    const FIRST_LINE: &str = "first line";
    const GENERATION: u64 = 4;
    const OTHER_SESSION: &str = "c-other";
    const OTHER_TEXT: &str = "other";
    const POLL_INTERVAL: Duration = Duration::from_millis(1);
    const RECIPIENT: &str = "c-recipient";
    const RECIPIENT_SOCKET: &str = "a.sock";
    const REPLY: &[u8] = b"accepted";
    const SESSION_RECORD: &str = "sessions/1.json";
    const SESSIONS: &str = "sessions";
    const STAFF: &str = "staff.json";
    const STAFF_INDEX: &str = "staff.index.json";
    const STAFF_ID: &str = "s00000000001";
    const TEXT: &str = "first line\nsecond <agent-message> line";
    const TRANSCRIPT: &str = "transcripts/project/c-recipient.jsonl";
    /// The records of an input from another session. The last one is the receipt.
    const TRANSCRIPT_RECORDS: &str =
        include_str!("../../../tests/fixtures/claude_transcript/idle.jsonl");
    const TRANSCRIPTS: &str = "transcripts";

    /// The process of a command. The usual test run gives it no command.
    #[test]
    fn command_process() -> ExitCode {
        env::var(COMMAND).map_or(ExitCode::SUCCESS, |command| {
            cli::run(
                iter::once(PROGRAM)
                    .chain(command.split(' '))
                    .map(OsString::from),
            )
        })
    }

    /// A Courier with its `listen` process, and a recipient.
    struct Fixture {
        listen:    OwnedChild,
        lines:     Mutex<BufReader<ChildStdout>>,
        recipient: UnixListener,
        settings:  Settings,
        folder:    TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let folder = fixture::short_folder();
            let path = |name: &str| folder.path().join(name);
            let settings = shared_fixture::settings(folder.path());

            let recipient = UnixListener::bind(path(RECIPIENT_SOCKET)).unwrap();
            let pid = Pid::from(process::id());
            let start = system_process::process_start(pid, &mut tests::ample()).unwrap();
            fs::create_dir(path(SESSIONS)).unwrap();
            for (file, session) in [
                (path(SESSION_RECORD), RECIPIENT),
                // `listen` finds the Courier through the record with the ID of its process.
                (
                    path(SESSIONS).join(format!("{pid}.{RECORD_EXTENSION}")),
                    COURIER,
                ),
            ] {
                let record = json!({
                    "pid": pid,
                    "sessionId": session,
                    "procStart": start,
                    "messagingSocketPath": path(RECIPIENT_SOCKET),
                });
                fs::write(file, record.to_string()).unwrap();
            }

            let transcript = path(TRANSCRIPT);
            fs::create_dir_all(transcript.parent().unwrap()).unwrap();
            fs::write(transcript, TRANSCRIPT_RECORDS).unwrap();

            let mut listen = command(&folder, &format!("listen --session {COURIER}"));
            let lines = Mutex::new(BufReader::new(listen.0.stdout.take().unwrap()));
            let fixture = Self {
                listen,
                lines,
                recipient,
                settings,
                folder,
            };
            fixture.write_staff(&json!({}));
            let deadline = tests::ample().deadline;
            while !fixture.endpoint_file().exists() {
                assert!(deadline.remaining().is_ok());
                thread::sleep(POLL_INTERVAL);
            }
            fixture
        }

        /// Writes the row of the Courier with the values of `changes`, and its index.
        fn write_staff(&self, changes: &Value) {
            let row = json!({
                "id": STAFF_ID,
                "kind": "session",
                "name": "courier",
                "current_session": COURIER,
                "home": "/home/a/.claude",
                "worktree": { "machine": SERVER, "path": "/w" },
                "duties": [Duty::ClaudeDelivery.to_string()],
                "delivery_generation": GENERATION,
            });
            let row = shared_fixture::changed(row, changes);
            let staff = self.path(STAFF);
            shared_fixture::replace_file(
                &staff,
                &json!({ "schema": 2, "rows": [row] }).to_string(),
            );
            // The replacement of an old index can wait for the disk.
            drop(fs::remove_file(self.path(STAFF_INDEX)));
            let words = ["build".into(), "--staff".into(), staff.into_os_string()];
            assert_eq!(
                routing::run(
                    Arguments::new("staff-index", words.into_iter()),
                    &self.settings
                ),
                ExitCode::SUCCESS
            );
        }

        fn path(&self, name: &str) -> PathBuf { self.folder.path().join(name) }

        fn run_root(&self) -> PathBuf { self.path(PROGRAM) }

        fn endpoint_file(&self) -> PathBuf {
            let session = NativeId::Claude(COURIER.to_owned());
            endpoint::folder(&self.run_root(), &session).join(ENDPOINT_FILE)
        }

        /// Waits for the next line of `listen` and gives its socket.
        fn next_request_socket(&self) -> PathBuf {
            let mut lines = self.lines.lock().unwrap();
            let deadline = tests::ample().deadline;
            loop {
                while lines.buffer().is_empty() {
                    stream::wait(
                        &mut [PollFd::new(lines.get_ref(), PollFlags::IN)],
                        &deadline,
                    )
                    .unwrap();
                    deadline.remaining().unwrap();
                    assert_ne!(lines.fill_buf().unwrap(), b"");
                }
                let mut line = String::new();
                assert_ne!(lines.read_line(&mut line).unwrap(), 0);
                if let Some(wake) = first_object(&line) {
                    return wake["request_socket"].as_str().unwrap().into();
                }
            }
        }

        /// Closes the input of `listen` and waits for its end.
        fn end_listen(&mut self) {
            drop(self.listen.0.stdin.take());
            let deadline = tests::ample().deadline;
            let status = loop {
                if let Some(status) = self.listen.0.try_wait().unwrap() {
                    break status;
                }
                assert!(deadline.remaining().is_ok());
                thread::sleep(POLL_INTERVAL);
            };
            assert!(status.success());
        }

        fn transport(&self) -> ClaudeTransport<'_> {
            ClaudeTransport {
                settings:    &self.settings,
                run_root:    self.run_root(),
                sessions:    self.path(SESSIONS),
                staff:       self.path(STAFF),
                transcripts: self.path(TRANSCRIPTS),
            }
        }

        fn prove(&self, native_id: &str) -> Result<ProvenRoute, RouteError> {
            self.transport().prove(
                &Destination {
                    native_id: NativeId::try_from(native_id).unwrap(),
                    owner:     ConversationOwner::Unlisted,
                },
                &mut tests::ample(),
            )
        }

        fn route(&self) -> ProvenRoute { self.prove(&format!("session:{RECIPIENT}")).unwrap() }

        /// Submits `TEXT` while `act` does the work of the Courier.
        fn submit(&self, answer: PreWrite, act: impl FnOnce(&Courier<'_>)) -> SubmitResult {
            let route = self.route();
            let submission = fixture::submission(TEXT);
            let result = thread::scope(|scope| {
                let sender = scope.spawn(|| {
                    self.transport()
                        .submit(&route, &submission, &|| answer, &mut tests::ample())
                });
                act(&Courier::wake(self));
                sender.join().unwrap()
            });
            self.assert_no_text();
            let folders: Vec<_> = fs::read_dir(self.run_root())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert_eq!(folders, [COURIER_FOLDER]);
            result
        }

        /// Requires that no file holds the text of the message.
        fn assert_no_text(&self) {
            let mut folders = vec![self.folder.path().to_owned()];
            while let Some(folder) = folders.pop() {
                for entry in fs::read_dir(folder).unwrap() {
                    let entry = entry.unwrap();
                    let kind = entry.file_type().unwrap();
                    if kind.is_dir() {
                        folders.push(entry.path());
                    } else if kind.is_file() {
                        let bytes = fs::read(entry.path()).unwrap();
                        let text = String::from_utf8_lossy(&bytes);
                        assert!(!text.contains(FIRST_LINE), "{}", entry.path().display());
                    }
                }
            }
        }

        fn assert_no_arrival(&self) {
            self.recipient.set_nonblocking(true).unwrap();
            let error = self.recipient.accept().unwrap_err();
            assert_eq!(error.kind(), ErrorKind::WouldBlock);
        }
    }

    /// Starts `words` as a child of this process, as the Courier does.
    fn command(folder: &TempDir, words: &str) -> OwnedChild {
        let path = |name: &str| folder.path().join(name);
        let child = Command::new(env::current_exe().unwrap())
            .args(["--exact", COMMAND_TEST, "--nocapture"])
            .env(COMMAND, words)
            .env("CONF_DIR", folder.path())
            .env("HOME", folder.path())
            .env("NOTIFIER_SESSIONS_DIR", path(SESSIONS))
            .env("STAFF_FILE", path(STAFF))
            .env("XDG_RUNTIME_DIR", folder.path())
            .env("XDG_STATE_HOME", path("state"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        OwnedChild(child)
    }

    /// The first JSON object in the output of a command. The test program prints other text also.
    fn first_object(output: &str) -> Option<Value> {
        Deserializer::from_str(&output[output.find('{')?..])
            .into_iter()
            .next()?
            .ok()
    }

    /// The work of the Courier for one request.
    struct Courier<'fixture> {
        fixture: &'fixture Fixture,
        socket:  PathBuf,
        request: Value,
    }

    impl<'fixture> Courier<'fixture> {
        /// Waits for the line of `listen` and gets the request.
        fn wake(fixture: &'fixture Fixture) -> Self {
            let mut courier = Self {
                fixture,
                socket: fixture.next_request_socket(),
                request: Value::Null,
            };
            let reply = courier.get_request();
            assert_eq!(reply.start_line, OK);
            courier.request = serde_json::from_slice(&reply.body).unwrap();
            courier
        }

        fn get_request(&self) -> HttpMessage {
            let mut budget = tests::ample();
            let stream = stream::connect(&self.socket).unwrap();
            http::write(&stream, GET_REQUEST, b"", budget.deadline).unwrap();
            HttpMessage::read(&stream, &mut budget).unwrap()
        }

        /// The hook input for the native tool call of the request.
        fn tool_call(&self) -> Value {
            json!({
                "session_id": COURIER,
                "hook_event_name": HOOK_EVENT,
                "tool_name": SEND_TOOL,
                "tool_input": {
                    "to": self.request["to"],
                    "message": self.request["message"],
                    "summary": self.request["summary"],
                },
            })
        }

        /// Runs `hook-check` and gives its decision.
        fn decision(&self, tool_call: &Value) -> Value {
            let mut child = command(&self.fixture.folder, "hook-check");
            let mut stdin = child.0.stdin.take().unwrap();
            stdin.write_all(tool_call.to_string().as_bytes()).unwrap();
            drop(stdin);
            let mut stdout = child.0.stdout.take().unwrap();
            let mut text = String::new();
            stdout.read_to_string(&mut text).unwrap();
            assert!(child.0.wait().unwrap().success());
            let decision = first_object(&text).unwrap()["hookSpecificOutput"].take();
            assert_eq!(decision["hookEventName"], HOOK_EVENT);
            decision
        }

        fn approve(&self) {
            assert_eq!(
                self.decision(&self.tool_call())["permissionDecision"],
                "allow"
            );
        }

        /// Requires that the tool call with this change is denied, and gives the reason.
        fn assert_denied(&self, change: impl FnOnce(&mut Value)) -> String {
            let mut tool_call = self.tool_call();
            change(&mut tool_call);
            let decision = self.decision(&tool_call);
            assert_eq!(decision["permissionDecision"], "deny", "{tool_call}");
            decision["permissionDecisionReason"]
                .as_str()
                .unwrap()
                .to_owned()
        }

        fn connect(&self) -> UnixStream {
            let address = self.request["to"].as_str().unwrap();
            UnixStream::connect(address.strip_prefix(UDS_PREFIX).unwrap()).unwrap()
        }

        /// Delivers `frame` as `session.send` does and gives the reply.
        fn deliver(&self, frame: &[u8]) -> Vec<u8> { exchange(self.connect(), frame) }
    }

    /// A connection that is refused gives an empty reply.
    fn exchange(mut stream: UnixStream, bytes: &[u8]) -> Vec<u8> {
        let mut reply = Vec::new();
        let _ = stream
            .write_all(bytes)
            .and_then(|()| stream.shutdown(Shutdown::Write))
            .and_then(|()| stream.read_to_end(&mut reply));
        reply
    }

    fn frame_of(text: &str) -> Vec<u8> { fixture::frame(&body::encode(text)).bytes().to_vec() }

    /// Requires that the Courier made no request that can go to the recipient.
    fn assert_no_request(result: &SubmitResult) {
        assert!(
            matches!(
                result,
                SubmitResult::Rejected(RejectionReason::NoRequest(_))
            ),
            "{result:?}"
        );
    }

    /// Requires the proof that no byte left.
    fn assert_nothing_written(result: &SubmitResult) {
        assert!(
            matches!(
                result,
                SubmitResult::Rejected(RejectionReason::NothingWritten(_))
            ),
            "{result:?}"
        );
    }

    /// Takes one connection to the recipient, answers it with `reply` and gives its bytes.
    fn receive(recipient: &UnixListener, reply: &[u8]) -> Vec<u8> {
        let deadline = tests::ample().deadline;
        recipient.set_nonblocking(true).unwrap();
        let stream = loop {
            stream::wait(&mut [PollFd::new(recipient, PollFlags::IN)], &deadline).unwrap();
            if let Some(stream) = stream::accept(recipient).unwrap() {
                break stream;
            }
        };
        let mut timed = TimedStream::new(&stream, deadline);
        let mut bytes = Vec::new();
        timed.read_to_end(&mut bytes).unwrap();
        // A sender that stopped does not read the reply, and a sender reads no more than its limit.
        let _ = timed.write_all(reply);
        bytes
    }

    #[test]
    fn an_approved_request_arrives_one_time_with_its_exact_bytes() {
        let fixture = Fixture::new();
        let frame = frame_of(TEXT);
        let result = fixture.submit(PreWrite::Proceed, |courier| {
            assert_eq!(courier.request["message"], TEXT);
            assert_eq!(courier.get_request().start_line, CONFLICT);
            courier.approve();
            let reason = courier.assert_denied(|_| {});
            assert_eq!(reason, "the pending request already has its approval");
            fixture.assert_no_text();
            // A connection that closes with no byte is not the request.
            drop(courier.connect());
            let first = courier.connect();
            let second = courier.connect();
            let mut replies = thread::scope(|scope| {
                let frame = &frame;
                let calls =
                    [first, second].map(|stream| scope.spawn(move || exchange(stream, frame)));
                assert_eq!(receive(&fixture.recipient, REPLY), *frame);
                calls.map(|call| call.join().unwrap())
            });
            // The sender takes one of the two connections.
            replies.sort_unstable();
            assert_eq!(replies, [&b""[..], REPLY]);
        });
        assert!(matches!(result, SubmitResult::Submitted), "{result:?}");
        fixture.assert_no_arrival();
    }

    #[test]
    fn a_request_without_a_usable_reply_is_uncertain() {
        let fixture = Fixture::new();
        let frame = frame_of(TEXT);
        let large = vec![b'a'; REPLY_BYTES + 1];
        for (reply, reason) in [
            (&b""[..], UncertainReason::Disconnected),
            (large.as_slice(), UncertainReason::UnknownReply),
        ] {
            let result = fixture.submit(PreWrite::Proceed, |courier| {
                courier.approve();
                thread::scope(|scope| {
                    let courier_reply = scope.spawn(|| courier.deliver(&frame));
                    assert_eq!(receive(&fixture.recipient, reply), frame);
                    assert_eq!(courier_reply.join().unwrap(), b"");
                });
            });
            assert_eq!(result, SubmitResult::Uncertain(reason));
        }
        fixture.assert_no_arrival();
    }

    #[test]
    fn a_request_that_is_not_the_approved_one_goes_nowhere() {
        type Act = fn(&Courier<'_>) -> Vec<u8>;
        let cases: [Act; 7] = [
            |courier| {
                courier.assert_denied(|call| call["tool_input"]["message"] = OTHER_TEXT.into());
                courier.deliver(&frame_of(OTHER_TEXT))
            },
            |courier| {
                let socket = courier.socket.with_file_name(DELIVER_SOCKET);
                let other = DeliveryId::new().compact();
                let other = socket.parent().unwrap().with_file_name(other);
                let address = format!("{UDS_PREFIX}{}", other.join(DELIVER_SOCKET).display());
                courier.assert_denied(|call| call["tool_input"]["to"] = address.into());
                courier.deliver(&frame_of(TEXT))
            },
            |courier| {
                let address = format!("{UDS_PREFIX}{}", courier.socket.display());
                assert!(address.ends_with(REQUEST_SOCKET));
                courier.assert_denied(|call| call["tool_input"]["to"] = address.into());
                courier.deliver(&frame_of(TEXT))
            },
            |courier| {
                courier.assert_denied(|call| call["session_id"] = RECIPIENT.into());
                courier.deliver(&frame_of(TEXT))
            },
            |courier| courier.deliver(&frame_of(TEXT)),
            |courier| {
                courier.approve();
                courier.deliver(&frame_of(OTHER_TEXT))
            },
            |courier| {
                courier.approve();
                courier.deliver(&frame_of(TEXT).repeat(2))
            },
        ];
        let fixture = Fixture::new();
        for (number, act) in cases.into_iter().enumerate() {
            let result = fixture.submit(PreWrite::Proceed, |courier| {
                assert_eq!(act(courier), b"", "case {number}");
            });
            assert_no_request(&result);
        }
        fixture.assert_no_arrival();
    }

    #[test]
    fn a_change_of_the_duty_holder_stops_the_submission() {
        let fixture = Fixture::new();
        let other_session = json!({ "current_session": OTHER_SESSION });
        for changes in [
            &json!({ "delivery_generation": GENERATION + 1 }),
            &other_session,
        ] {
            fixture.write_staff(&json!({}));
            let result = fixture.submit(PreWrite::Proceed, |courier| {
                courier.approve();
                fixture.write_staff(changes);
                courier.deliver(&frame_of(TEXT));
            });
            assert_nothing_written(&result);
        }

        fixture.write_staff(&json!({}));
        let result = fixture.submit(PreWrite::Proceed, |courier| {
            fixture.write_staff(&other_session);
            courier.assert_denied(|_| {});
            courier.deliver(&frame_of(TEXT));
        });
        assert_no_request(&result);
        fixture.assert_no_arrival();
    }

    #[test]
    fn the_same_listen_gets_the_wake_of_a_new_generation() {
        let fixture = Fixture::new();
        let old_route = fixture.route();
        fixture.write_staff(&json!({ "delivery_generation": GENERATION + 1 }));
        assert_ne!(fixture.route(), old_route);

        let frame = frame_of(TEXT);
        let result = fixture.submit(PreWrite::Proceed, |courier| {
            courier.approve();
            thread::scope(|scope| {
                let reply = scope.spawn(|| courier.deliver(&frame));
                assert_eq!(receive(&fixture.recipient, REPLY), frame);
                assert_eq!(reply.join().unwrap(), REPLY);
            });
        });
        assert!(matches!(result, SubmitResult::Submitted), "{result:?}");
    }

    #[test]
    fn the_old_listen_gets_no_wake_after_the_duty_moves() {
        let fixture = Fixture::new();
        fixture.write_staff(&json!({ "current_session": OTHER_SESSION }));
        let transport = fixture.transport();
        let budget = &mut tests::ample();
        let route = ProvenRoute::Claude(ClaudeRoute {
            session: ClaudeSession(RECIPIENT.to_owned()),
            courier: transport.courier(budget).unwrap(),
            cursor:  receipt::transcript_end(&transport.transcripts, RECIPIENT, budget).unwrap(),
        });
        let result = transport.submit(
            &route,
            &fixture::submission(TEXT),
            &|| PreWrite::Proceed,
            &mut tests::ample(),
        );
        assert_nothing_written(&result);

        // The next line of `listen` is the one of the next request.
        fixture.write_staff(&json!({}));
        let result = fixture.submit(PreWrite::Stop, |courier| {
            courier.approve();
            courier.deliver(&frame_of(TEXT));
        });
        assert!(
            matches!(result, SubmitResult::Rejected(RejectionReason::Stopped)),
            "{result:?}"
        );
    }

    #[test]
    fn a_wake_for_another_conversation_gives_no_line() {
        let fixture = Fixture::new();
        let text = fs::read(fixture.endpoint_file()).unwrap();
        let mut endpoint: Endpoint = serde_json::from_slice(&text).unwrap();
        let mut wake = |session: &str| {
            endpoint.session = NativeId::Claude(session.to_owned());
            let socket = SendFolder::new(&fixture.run_root(), DeliveryId::new()).request_socket();
            endpoint.wake(socket.clone(), &mut tests::ample()).unwrap();
            socket
        };
        wake(OTHER_SESSION);
        let request_socket = wake(COURIER);
        assert_eq!(fixture.next_request_socket(), request_socket);
    }

    #[test]
    fn an_approved_request_stops_before_its_first_byte() {
        let fixture = Fixture::new();
        let result = fixture.submit(PreWrite::Stop, |courier| {
            courier.approve();
            courier.deliver(&frame_of(TEXT));
        });
        assert!(
            matches!(result, SubmitResult::Rejected(RejectionReason::Stopped)),
            "{result:?}"
        );
        // The connection is there before the last answer of the caller, and it carries no byte.
        assert_eq!(receive(&fixture.recipient, REPLY), b"");

        let result = fixture.submit(PreWrite::Proceed, |courier| {
            courier.approve();
            fs::remove_file(fixture.path(SESSION_RECORD)).unwrap();
            courier.deliver(&frame_of(TEXT));
        });
        assert_nothing_written(&result);
        fixture.assert_no_arrival();
    }

    #[test]
    fn a_submission_without_a_listener_writes_nothing() {
        let mut fixture = Fixture::new();
        let route = fixture.route();
        let submission = fixture::submission(TEXT);
        fixture.end_listen();
        let result = fixture.transport().submit(
            &route,
            &submission,
            &|| PreWrite::Proceed,
            &mut tests::ample(),
        );
        assert_nothing_written(&result);
        fixture.assert_no_arrival();
    }

    #[test]
    fn a_stored_route_finds_the_receipt_of_its_submission() {
        let fixture = Fixture::new();
        let route = serde_json::to_string(&fixture.route()).unwrap();
        let mut route: ProvenRoute = serde_json::from_str(&route).unwrap();
        let submission = fixture::submission(TEXT);
        let transport = fixture.transport();
        let mut check = || transport.check(&mut route, &submission, &mut tests::ample());
        assert_eq!(check(), ReceiptCheck::NotFound);

        let mut record: Value =
            serde_json::from_str(TRANSCRIPT_RECORDS.lines().next_back().unwrap()).unwrap();
        record["message"] = fixture::user_row(&body::encode(TEXT))["message"].take();
        let mut transcript = OpenOptions::new()
            .append(true)
            .open(fixture.path(TRANSCRIPT))
            .unwrap();
        writeln!(transcript, "{record}").unwrap();
        assert_eq!(check(), ReceiptCheck::Confirmed);
        // The cursor stays before the receipt, so a repeated check gives the same answer.
        assert_eq!(check(), ReceiptCheck::Confirmed);
    }

    #[test]
    fn a_route_needs_the_transcript_of_the_recipient() {
        let fixture = Fixture::new();
        fs::remove_file(fixture.path(TRANSCRIPT)).unwrap();
        assert!(matches!(
            fixture.prove(&format!("session:{RECIPIENT}")),
            Err(RouteError::NoTranscript)
        ));
    }

    #[test]
    fn a_route_needs_the_current_courier_and_a_live_recipient() {
        let mut fixture = Fixture::new();
        let recipient = format!("session:{RECIPIENT}");
        assert!(matches!(
            fixture.prove("codex:a"),
            Err(RouteError::WrongFamily)
        ));
        assert!(matches!(
            fixture.prove(&format!("session:{OTHER_SESSION}")),
            Err(RouteError::NotLive)
        ));
        for changes in [
            json!({ "duties": [] }),
            json!({ "exited": { "since": "" } }),
            json!({ "current_session": "" }),
            json!({ "worktree": { "machine": LAPTOP, "path": "/w" } }),
        ] {
            fixture.write_staff(&changes);
            let result = fixture.prove(&recipient);
            assert!(matches!(result, Err(RouteError::NoCourier)), "{changes}");
        }
        fixture.write_staff(&json!({ "current_session": OTHER_SESSION }));
        assert!(matches!(
            fixture.prove(&recipient),
            Err(RouteError::StaleEndpoint)
        ));

        fixture.write_staff(&json!({}));
        let file = fixture.endpoint_file();
        let text = fs::read_to_string(&file).unwrap();
        let endpoint: Value = serde_json::from_str(&text).unwrap();
        for changes in [
            json!({ "session": format!("session:{OTHER_SESSION}") }),
            // Another process has the ID of the Courier process now.
            json!({ "start": "1" }),
        ] {
            let endpoint = shared_fixture::changed(endpoint.clone(), &changes);
            shared_fixture::replace_file(&file, &endpoint.to_string());
            let result = fixture.prove(&recipient);
            assert!(
                matches!(result, Err(RouteError::StaleEndpoint)),
                "{changes}"
            );
        }

        fixture.end_listen();
        assert!(!file.exists());
        assert!(matches!(
            fixture.prove(&recipient),
            Err(RouteError::StaleEndpoint)
        ));
    }

    #[test]
    fn a_route_needs_this_machine_and_a_listen_process() {
        let mut fixture = Fixture::new();
        let recipient = format!("session:{RECIPIENT}");
        let this = fixture.settings.machines.this.take();
        assert!(matches!(
            fixture.prove(&recipient),
            Err(RouteError::ThisMachine)
        ));
        fixture.settings.machines.this = this;
        assert!(fixture.prove(&recipient).is_ok());

        // A process that a signal ended leaves its files. `wait` closes an input that the child
        // still has, and `listen` can then remove its files before the signal ends it.
        let _input = fixture.listen.0.stdin.take().unwrap();
        fixture.listen.0.kill().unwrap();
        fixture.listen.0.wait().unwrap();
        assert!(fixture.endpoint_file().exists());
        assert!(matches!(
            fixture.prove(&recipient),
            Err(RouteError::StaleEndpoint)
        ));
    }

    #[test]
    fn a_stored_route_names_a_claude_conversation_only() {
        let route = json!({
            "kind": "claude",
            "session": format!("session:{RECIPIENT}"),
            "courier": {
                "staff_id": STAFF_ID,
                "session": format!("session:{COURIER}"),
                "generation": GENERATION,
                "machine": SERVER,
            },
            "cursor": {
                "path": "/a.jsonl",
                "identity": { "device": 1, "inode": 2 },
                "position": { "after": { "offset": 3, "byte": 10 } },
            },
        });
        let read: ProvenRoute = serde_json::from_value(route.clone()).unwrap();
        assert_eq!(serde_json::to_value(read).unwrap(), route);
        let mut other = route;
        other["session"] = "codex:a".into();
        assert!(serde_json::from_value::<ProvenRoute>(other).is_err());
    }
}
