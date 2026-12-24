//! The complete route through the commands `listen` and `hook-check`.
//!
//! This process is the sender, the Courier and the recipient, because each command accepts only
//! a peer that runs the same program.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::BufRead;
use std::io::BufReader;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Write;
use std::iter;
use std::net::Shutdown;
use std::num::NonZeroU64;
use std::os::unix::net::SocketAddr;
use std::os::unix::net::UnixListener;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process;
use std::process::Child;
use std::process::ChildStdout;
use std::process::Command;
use std::process::ExitCode;
use std::process::Stdio;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use serde_json::Deserializer;
use serde_json::Value;
use serde_json::json;
use tempfile::Builder;
use tempfile::TempDir;

use super::ClaudeTransport;
use super::connection_tests;
use super::constants::CONFLICT;
use super::constants::COURIER_FOLDER;
use super::constants::DELIVER_SOCKET;
use super::constants::ENDPOINT_FILE;
use super::constants::GET_REQUEST;
use super::constants::OK;
use super::constants::REQUEST_SOCKET;
use super::constants::SEND_FOLDER;
use super::constants::SEND_TOOL;
use super::constants::UDS_PREFIX;
use super::constants::WAKE_SOCKET;
use super::endpoint;
use super::frame;
use super::http;
use super::http::HttpMessage;
use super::request::SendFolder;
use super::stream;
use crate::budget::Deadline;
use crate::budget::tests;
use crate::cli;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::constants;
use crate::constants::PROGRAM;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::identity::MachineName;
use crate::identity::NativeId;
use crate::process as system_process;
use crate::process::Pid;
use crate::routing;
use crate::transport::ConversationOwner;
use crate::transport::Destination;
use crate::transport::PreWrite;
use crate::transport::ProvenRoute;
use crate::transport::RejectionReason;
use crate::transport::RouteError;
use crate::transport::Submission;
use crate::transport::SubmitResult;
use crate::transport::Transport;

/// The variable with the words of the command that `command_process` runs.
const COMMAND: &str = "COURIER_TEST_COMMAND";
const COMMAND_TEST: &str = "transport::claude::route_tests::command_process";
const COURIER: &str = "c-courier";
const GENERATION: u64 = 4;
const RECIPIENT: &str = "c-recipient";
const REPLY: &[u8] = b"accepted";
const TEXT: &str = "first line\nsecond <agent-message> line";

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

#[test]
fn the_longest_socket_paths_of_this_user_fit_the_system() {
    let run_root = constants::run_root().unwrap();
    let send_folder = SendFolder::new(&run_root, DeliveryId::new());
    let deliver_address = send_folder.address();
    for path in [
        send_folder.request_socket(),
        deliver_address.strip_prefix(UDS_PREFIX).unwrap().into(),
        endpoint::folder(&run_root, NonZeroU64::MAX).join(WAKE_SOCKET),
    ] {
        let result = SocketAddr::from_pathname(&path);
        assert!(
            result.is_ok(),
            "{} has {} bytes: {result:?}",
            path.display(),
            path.as_os_str().len()
        );
    }
}

/// A folder whose path leaves room for the path of a socket.
pub(super) fn short_folder() -> TempDir { Builder::new().tempdir_in("/tmp").unwrap() }

pub(super) fn submission(text: &str) -> Submission {
    Submission {
        delivery: DeliveryId::new(),
        text:     text.to_owned(),
        checksum: Checksum::of(text),
    }
}

/// A Courier with its `listen` process, and a recipient. The drop ends the process.
struct Fixture {
    listen:    Child,
    lines:     Mutex<BufReader<ChildStdout>>,
    recipient: UnixListener,
    settings:  Settings,
    folder:    TempDir,
}

impl Drop for Fixture {
    fn drop(&mut self) { self.end_listen(); }
}

impl Fixture {
    fn new() -> Self {
        let folder = short_folder();
        let path = |name: &str| folder.path().join(name);
        fs::write(
            path("machines.conf"),
            "aliases=server laptop\nserver.platform=linux\nserver.hosts=box\n\
             laptop.platform=darwin\nlaptop.hosts=book\n",
        )
        .unwrap();
        let mut settings = Settings::load(folder.path());
        settings.machines.this = Some(MachineName::try_from("server").unwrap());

        let recipient = UnixListener::bind(path("a.sock")).unwrap();
        let pid = Pid::from(process::id());
        fs::create_dir(path("sessions")).unwrap();
        fs::write(
            path("sessions/1.json"),
            json!({
                "pid": pid,
                "sessionId": RECIPIENT,
                "procStart": system_process::process_start(pid, &mut tests::ample()).unwrap(),
                "messagingSocketPath": path("a.sock"),
            })
            .to_string(),
        )
        .unwrap();

        let mut listen = command(
            &folder,
            &format!("listen --session {COURIER} --generation {GENERATION}"),
        );
        let lines = Mutex::new(BufReader::new(listen.stdout.take().unwrap()));
        let fixture = Self {
            listen,
            lines,
            recipient,
            settings,
            folder,
        };
        fixture.write_staff(&json!({}));
        while !fixture.endpoint_file().exists() {
            thread::sleep(Duration::from_millis(1));
        }
        fixture
    }

    /// Writes the row of the Courier with the values of `changes`, and its index.
    fn write_staff(&self, changes: &Value) {
        let mut row = json!({
            "id": "s00000000001",
            "kind": "session",
            "name": "courier",
            "current_session": COURIER,
            "home": "/home/a/.claude",
            "worktree": { "machine": "server", "path": "/w" },
            "duties": ["claude-delivery"],
            "delivery_generation": GENERATION,
        });
        for (key, value) in changes.as_object().unwrap() {
            row[key] = value.clone();
        }
        // A second write to one file can wait for the disk.
        for name in ["staff.json", "staff.index.json"] {
            drop(fs::remove_file(self.path(name)));
        }
        let staff = self.path("staff.json");
        fs::write(&staff, json!({ "schema": 2, "rows": [row] }).to_string()).unwrap();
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
        self.run_root()
            .join(COURIER_FOLDER)
            .join(GENERATION.to_string())
            .join(ENDPOINT_FILE)
    }

    /// Closes the input of `listen` and waits for its end.
    fn end_listen(&mut self) {
        assert!(self.listen.wait().is_ok_and(|status| status.success()));
    }

    fn transport(&self) -> ClaudeTransport<'_> {
        ClaudeTransport {
            settings: &self.settings,
            run_root: self.run_root(),
            sessions: self.path("sessions"),
            staff:    self.path("staff.json"),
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
        let submission = submission(TEXT);
        let result = thread::scope(|scope| {
            let sender = scope.spawn(|| {
                self.transport()
                    .submit(&route, &submission, &|| answer, &mut tests::ample())
            });
            act(&Courier::wake(self));
            sender.join().unwrap()
        });
        self.assert_no_text();
        assert_eq!(
            fs::read_dir(self.run_root().join(SEND_FOLDER))
                .unwrap()
                .count(),
            0
        );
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
                    assert!(!text.contains("first line"), "{}", entry.path().display());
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
fn command(folder: &TempDir, words: &str) -> Child {
    let path = |name: &str| folder.path().join(name);
    Command::new(env::current_exe().unwrap())
        .args(["--exact", COMMAND_TEST, "--nocapture"])
        .env(COMMAND, words)
        .env("CONF_DIR", folder.path())
        .env("HOME", folder.path())
        .env("STAFF_FILE", path("staff.json"))
        .env("XDG_RUNTIME_DIR", folder.path())
        .env("XDG_STATE_HOME", path("state"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap()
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
        let mut lines = fixture.lines.lock().unwrap();
        let wake = loop {
            let mut line = String::new();
            assert_ne!(lines.read_line(&mut line).unwrap(), 0);
            if let Some(wake) = first_object(&line) {
                break wake;
            }
        };
        drop(lines);
        let mut courier = Self {
            fixture,
            socket: wake["request_socket"].as_str().unwrap().into(),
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
            "hook_event_name": "PreToolUse",
            "tool_name": SEND_TOOL,
            "tool_input": {
                "to": self.request["to"],
                "message": self.request["message"],
                "summary": self.request["summary"],
            },
        })
    }

    /// Runs `hook-check` and gives its decision.
    fn decision(&self, tool_call: &Value) -> String {
        let mut child = command(&self.fixture.folder, "hook-check");
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(tool_call.to_string().as_bytes()).unwrap();
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        let decision = &first_object(&text).unwrap()["hookSpecificOutput"];
        assert_eq!(decision["hookEventName"], "PreToolUse");
        decision["permissionDecision"].as_str().unwrap().to_owned()
    }

    fn approve(&self) {
        assert_eq!(self.decision(&self.tool_call()), "allow");
    }

    /// Requires that the tool call with this change is denied.
    fn assert_denied(&self, change: impl FnOnce(&mut Value)) {
        let mut tool_call = self.tool_call();
        change(&mut tool_call);
        assert_eq!(self.decision(&tool_call), "deny", "{tool_call}");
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

fn frame_of(text: &str) -> Vec<u8> {
    connection_tests::frame(&frame::encode_body(text))
        .bytes()
        .to_vec()
}

#[test]
fn an_approved_request_arrives_one_time_with_its_exact_bytes() {
    let fixture = Fixture::new();
    let listener = fixture.recipient.try_clone().unwrap();
    let recipient = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).unwrap();
        stream.write_all(REPLY).unwrap();
        bytes
    });
    let frame = frame_of(TEXT);
    let result = fixture.submit(PreWrite::Proceed, |courier| {
        assert_eq!(courier.request["message"], TEXT);
        assert_eq!(courier.get_request().start_line, CONFLICT);
        courier.approve();
        courier.assert_denied(|_| {});
        fixture.assert_no_text();
        // The first connection is first in the queue, so the sender does not accept the second.
        let first = courier.connect();
        let second = courier.connect();
        let (first, second) = thread::scope(|scope| {
            let second = scope.spawn(|| exchange(second, &frame));
            (exchange(first, &frame), second.join().unwrap())
        });
        assert_eq!(first, REPLY);
        assert_eq!(second, b"");
    });
    assert_eq!(result, SubmitResult::Submitted);
    assert_eq!(recipient.join().unwrap(), frame);
    fixture.assert_no_arrival();
}

#[test]
fn a_request_that_is_not_the_approved_one_goes_nowhere() {
    type Act = fn(&Courier<'_>) -> Vec<u8>;
    let cases: [Act; 7] = [
        |courier| {
            courier.assert_denied(|call| call["tool_input"]["message"] = "other".into());
            courier.deliver(&frame_of("other"))
        },
        |courier| {
            let socket = courier.socket.with_file_name(DELIVER_SOCKET);
            let other = DeliveryId::new().to_string();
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
            courier.deliver(&frame_of("other"))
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
        assert_eq!(
            result,
            SubmitResult::Rejected(RejectionReason::NoRequest),
            "case {number}"
        );
    }
    fixture.assert_no_arrival();
}

#[test]
fn a_new_generation_of_the_courier_stops_the_submission() {
    let fixture = Fixture::new();
    let changes = json!({ "delivery_generation": GENERATION + 1 });
    let result = fixture.submit(PreWrite::Proceed, |courier| {
        courier.approve();
        fixture.write_staff(&changes);
        courier.deliver(&frame_of(TEXT));
    });
    assert_eq!(
        result,
        SubmitResult::Rejected(RejectionReason::NothingWritten)
    );

    fixture.write_staff(&json!({}));
    let result = fixture.submit(PreWrite::Proceed, |courier| {
        fixture.write_staff(&changes);
        courier.assert_denied(|_| {});
        courier.deliver(&frame_of(TEXT));
    });
    assert_eq!(result, SubmitResult::Rejected(RejectionReason::NoRequest));
    fixture.assert_no_arrival();
}

#[test]
fn an_approved_request_stops_before_its_first_byte() {
    let fixture = Fixture::new();
    let result = fixture.submit(PreWrite::Stop, |courier| {
        courier.approve();
        courier.deliver(&frame_of(TEXT));
    });
    assert_eq!(result, SubmitResult::Rejected(RejectionReason::Stopped));

    let result = fixture.submit(PreWrite::Proceed, |courier| {
        courier.approve();
        fs::remove_file(fixture.path("sessions/1.json")).unwrap();
        courier.deliver(&frame_of(TEXT));
    });
    assert_eq!(
        result,
        SubmitResult::Rejected(RejectionReason::NothingWritten)
    );
    fixture.assert_no_arrival();
}

#[test]
fn a_courier_that_makes_no_request_ends_the_submission() {
    let mut fixture = Fixture::new();
    let route = fixture.route();
    let submit = |fixture: &Fixture| {
        let mut budget = tests::ample();
        budget.deadline = Deadline::after(Duration::from_millis(200));
        fixture.transport().submit(
            &route,
            &submission(TEXT),
            &|| PreWrite::Proceed,
            &mut budget,
        )
    };
    assert_eq!(
        submit(&fixture),
        SubmitResult::Rejected(RejectionReason::NoRequest)
    );
    fixture.end_listen();
    assert_eq!(
        submit(&fixture),
        SubmitResult::Rejected(RejectionReason::NothingWritten)
    );
    fixture.assert_no_arrival();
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
        fixture.prove("session:c-other"),
        Err(RouteError::NotLive)
    ));
    for changes in [
        json!({ "duties": [] }),
        json!({ "exited": { "since": "" } }),
        json!({ "current_session": "" }),
        json!({ "worktree": { "machine": "laptop", "path": "/w" } }),
    ] {
        fixture.write_staff(&changes);
        let result = fixture.prove(&recipient);
        assert!(matches!(result, Err(RouteError::NoCourier)), "{changes}");
    }
    for changes in [
        json!({ "current_session": "c-other" }),
        json!({ "delivery_generation": GENERATION + 1 }),
    ] {
        fixture.write_staff(&changes);
        let result = fixture.prove(&recipient);
        assert!(
            matches!(result, Err(RouteError::StaleEndpoint)),
            "{changes}"
        );
    }

    fixture.write_staff(&json!({}));
    let file = fixture.endpoint_file();
    let text = fs::read_to_string(&file).unwrap();
    let mut endpoint: Value = serde_json::from_str(&text).unwrap();
    // Another process has the ID of the Courier process now.
    endpoint["start"] = "1".into();
    fs::remove_file(&file).unwrap();
    fs::write(&file, endpoint.to_string()).unwrap();
    assert!(matches!(
        fixture.prove(&recipient),
        Err(RouteError::StaleEndpoint)
    ));

    fixture.end_listen();
    assert!(!file.exists());
    assert!(matches!(
        fixture.prove(&recipient),
        Err(RouteError::StaleEndpoint)
    ));
}
