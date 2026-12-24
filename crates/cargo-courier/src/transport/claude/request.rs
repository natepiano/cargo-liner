//! The one pending request of a sender and the two calls that it answers.

use std::fs;
use std::io::Error;
use std::os::unix::net::UnixListener;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::path::PathBuf;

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
use super::constants::REQUEST_SOCKET;
use super::constants::SEND_FOLDER;
use super::constants::SUMMARY_CHARACTERS;
use super::constants::UDS_PREFIX;
use super::constants::VERIFY_LIMITS;
use super::endpoint::Endpoint;
use super::http;
use super::http::HttpError;
use super::http::HttpMessage;
use super::peer::PeerError;
use super::peer::Program;
use super::stream;
use crate::bounded::json_shape;
use crate::budget::Budget;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::identity::NativeId;
use crate::process;
use crate::process::ProcessError;
use crate::transport::Submission;

/// The folder with the two sockets of one request.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct SendFolder(PathBuf);

impl SendFolder {
    pub(super) fn new(run_root: &Path, delivery: DeliveryId) -> Self {
        Self(run_root.join(SEND_FOLDER).join(delivery.to_string()))
    }

    /// The folder that can hold `socket`. The caller compares the path of the socket.
    pub(super) fn around(run_root: &Path, socket: &Path) -> Option<Self> {
        let name = socket.parent()?.file_name()?.to_str()?;
        DeliveryId::try_from(name)
            .ok()
            .map(|delivery| Self::new(run_root, delivery))
    }

    /// Whether `address` is a socket below the folder of the requests.
    pub(super) fn covers(run_root: &Path, address: &str) -> bool {
        address
            .strip_prefix(UDS_PREFIX)
            .is_some_and(|path| Path::new(path).starts_with(run_root.join(SEND_FOLDER)))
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

/// Something that the sender gives one time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Single {
    Open,
    Used,
}

/// The process that calls the sender.
#[derive(Clone, Copy)]
enum Caller {
    Courier,
    HookCheck,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum RequestError {
    #[error(transparent)]
    Process(#[from] ProcessError),
    #[error("the sockets of the request")]
    Io(#[from] Error),
}

/// Why a call gets no reply.
#[derive(Debug, thiserror::Error)]
enum CallError {
    #[error(transparent)]
    Peer(#[from] PeerError),
    #[error(transparent)]
    Http(#[from] HttpError),
    #[error("write the reply")]
    Form(#[from] SerdeError),
    #[error("write the reply")]
    Io(#[from] Error),
}

/// One request that exists only in the memory of the sender. The drop removes its sockets.
pub(super) struct PendingRequest<'request> {
    folder:        SendFolder,
    /// Answers `GET /request` and `POST /verify`.
    calls:         UnixListener,
    /// Takes the native request of the Courier.
    deliveries:    UnixListener,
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
        let program = Program::current()?;
        let folder = SendFolder::new(run_root, submission.delivery);
        stream::create_folder(&folder.0)?;
        let sockets = stream::listen(&folder.request_socket()).and_then(|calls| {
            stream::listen(&folder.deliver_socket()).map(|deliveries| (calls, deliveries))
        });
        let (calls, deliveries) = match sockets {
            Ok(sockets) => sockets,
            Err(error) => {
                remove(&folder);
                return Err(error.into());
            },
        };
        Ok(Self {
            approved_call: ToolCallFacts {
                session:       courier.session.clone(),
                to:            folder.address(),
                checksum:      submission.checksum.clone(),
                message_bytes: submission.text.len(),
            },
            folder,
            calls,
            deliveries,
            courier,
            program,
            submission,
            body: Single::Open,
            approval: Single::Open,
        })
    }

    pub(super) fn socket(&self) -> PathBuf { self.folder.request_socket() }

    /// Answers the calls until the Courier connects to deliver the request. A connection of
    /// another process is closed.
    pub(super) fn serve(&mut self, budget: &mut Budget) -> Result<UnixStream, Error> {
        loop {
            stream::wait(
                &mut [
                    PollFd::new(&self.calls, PollFlags::IN),
                    PollFd::new(&self.deliveries, PollFlags::IN),
                ],
                &budget.deadline,
            )?;
            if let Some(stream) = stream::accept(&self.calls)? {
                // A call that fails gets no reply, and the request stays open for the next call.
                let _ = self.answer(&stream, budget);
            } else if let Some(stream) = stream::accept(&self.deliveries)?
                && matches!(self.caller(&stream, budget), Ok(Caller::Courier))
            {
                return Ok(stream);
            }
        }
    }

    /// Whether a hook check got the one approval.
    pub(super) fn is_approved(&self) -> bool { self.approval == Single::Used }

    fn answer(&mut self, stream: &UnixStream, budget: &mut Budget) -> Result<(), CallError> {
        let caller = self.caller(stream, budget)?;
        let message = HttpMessage::read(stream, budget)?;
        let (status, body) = match (caller, message.start_line.as_str()) {
            (Caller::Courier, GET_REQUEST) => match self.body.take() {
                Single::Open => (OK, self.body()?),
                Single::Used => (CONFLICT, Vec::new()),
            },
            (Caller::HookCheck, POST_VERIFY) => {
                (OK, serde_json::to_vec(&self.decide(&message.body))?)
            },
            _ => (NOT_FOUND, Vec::new()),
        };
        Ok(http::write(stream, status, &body, budget.deadline)?)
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

impl Drop for PendingRequest<'_> {
    fn drop(&mut self) { remove(&self.folder); }
}

impl Single {
    /// Gives the state before this use.
    const fn take(&mut self) -> Self { std::mem::replace(self, Self::Used) }
}

/// A folder that stays holds two sockets with no listener and no text.
fn remove(folder: &SendFolder) { let _ = fs::remove_dir_all(&folder.0); }

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process as unix_process;
    use std::path::Path;
    use std::path::PathBuf;
    use std::process::Child;
    use std::process::Command;
    use std::process::Stdio;
    use std::time::Duration;

    use serde_json::Value;
    use serde_json::json;
    use tempfile::TempDir;

    use super::CONFLICT;
    use super::DELIVER_SOCKET;
    use super::Decision;
    use super::Endpoint;
    use super::GET_REQUEST;
    use super::HttpError;
    use super::HttpMessage;
    use super::NOT_FOUND;
    use super::OK;
    use super::POST_VERIFY;
    use super::PendingRequest;
    use super::REQUEST_SOCKET;
    use super::SEND_FOLDER;
    use super::SendFolder;
    use super::UDS_PREFIX;
    use super::http;
    use super::stream;
    use crate::budget::Deadline;
    use crate::budget::tests;
    use crate::constants::PRIVATE_FOLDER_MODE;
    use crate::identity::DeliveryId;
    use crate::identity::NativeId;
    use crate::process;
    use crate::process::Pid;
    use crate::transport::Submission;
    use crate::transport::claude::constants::CONTENT_LENGTH;
    use crate::transport::claude::constants::MESSAGE_BYTES;
    use crate::transport::claude::route_tests;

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
                folder:     route_tests::short_folder(),
                courier:    Endpoint {
                    generation: 4.try_into().unwrap(),
                    session: NativeId::try_from("session:c-1").unwrap(),
                    pid,
                    start: process::process_start(pid, &mut tests::ample()).unwrap(),
                    wake_socket: PathBuf::new(),
                },
                submission: route_tests::submission(TEXT),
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
            let mut facts = json!({
                "session": "session:c-1",
                "to": SendFolder::new(self.folder.path(), self.submission.delivery).address(),
                "message_sha256": self.submission.checksum,
                "message_bytes": TEXT.len(),
            });
            for (key, value) in changes.as_object().unwrap() {
                facts[key] = value.clone();
            }
            facts.to_string().into_bytes()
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
            let call = stream::accept(&request.calls).unwrap().unwrap();
            let _ = request.answer(&call, &mut budget);
        }
        callers
            .iter()
            .map(|caller| HttpMessage::read(caller, &mut budget))
            .collect()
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
            json!({ "message_sha256": route_tests::submission("other").checksum }),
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
                "v": 1,
                "delivery": fixture.submission.delivery.to_string(),
                "to": folder.address(),
                "message": TEXT,
                "summary": "first line",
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
        let head = format!(
            "{POST_VERIFY}\r\n{CONTENT_LENGTH}: {}\r\n\r\n",
            MESSAGE_BYTES + 1
        );
        let mut caller = stream::connect(&request.socket()).unwrap();
        caller.write_all(head.as_bytes()).unwrap();
        let call = stream::accept(&request.calls).unwrap().unwrap();
        let mut budget = tests::ample();
        assert!(request.answer(&call, &mut budget).is_err());
        drop(call);
        assert!(HttpMessage::read(&caller, &mut budget).is_err());
        assert!(!request.is_approved());
    }

    /// A process that is not a parent of this one. The drop ends its input and so the process.
    struct Stranger(Child);

    impl Stranger {
        fn start() -> Self {
            Self(
                Command::new("cat")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .spawn()
                    .unwrap(),
            )
        }
    }

    impl Drop for Stranger {
        fn drop(&mut self) { let _ = self.0.wait(); }
    }

    #[test]
    fn a_process_of_another_courier_gets_no_answer() {
        let stranger = Stranger::start();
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
        let mut budget = tests::ample();
        budget.deadline = Deadline::after(Duration::from_millis(100));
        assert!(request.serve(&mut budget).is_err());

        let courier = Fixture::called_by_courier();
        let mut request = courier.open();
        let _caller = stream::connect(&request.folder.deliver_socket()).unwrap();
        assert!(request.serve(&mut tests::ample()).is_ok());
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
    fn only_the_exact_address_names_a_request() {
        let root = Path::new("/run/courier");
        let folder = SendFolder::new(root, DeliveryId::new());
        let address = folder.address();
        assert_eq!(SendFolder::at_address(root, &address), Some(folder));
        for address in [
            address.replace(DELIVER_SOCKET, REQUEST_SOCKET),
            address.replace(SEND_FOLDER, "other"),
            address.replace("/send/", "/send/../send/"),
            format!("{UDS_PREFIX}/run/courier/send/one/{DELIVER_SOCKET}"),
        ] {
            assert_eq!(SendFolder::at_address(root, &address), None, "{address}");
        }
    }
}
