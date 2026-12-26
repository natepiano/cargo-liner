//! The JSON-RPC requests to a Codex server.

use std::io::Error;
use std::io::ErrorKind;
use std::os::unix::net::UnixStream;

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Map;
use serde_json::Value;
use serde_json::json;

use super::constants::CLIENT_NAME;
use super::constants::CLIENT_VERSION;
use super::constants::INITIALIZE;
use super::constants::INITIALIZED;
use super::constants::JSON_RPC_VERSION;
use super::constants::QUEUE_ADD;
use super::constants::REPLY_LIMITS;
use super::websocket::WebSocket;
use super::websocket::WebSocketError;
use crate::bounded::json_shape;
use crate::bounded::json_shape::JsonError;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::DeadlineError;
use crate::stream::WriteError;
use crate::transport::RejectionReason;
use crate::transport::RouteError;
use crate::transport::Submission;
use crate::transport::SubmitResult;
use crate::transport::UncertainReason;

/// A connection to a server that permits the calls of the native queue.
#[derive(Debug)]
pub(super) struct Client {
    socket:   WebSocket,
    /// The number of requests, which is the ID of the last one.
    requests: u64,
}

impl Client {
    /// Starts the protocol on `stream`. A server that refuses the calls of the queue gives an
    /// error.
    pub(super) fn connect(stream: UnixStream, budget: &mut Budget) -> Result<Self, ClientError> {
        let mut client = Self {
            socket:   WebSocket::open(stream, budget)?,
            requests: 0,
        };
        let parameters = json!({
            "clientInfo": { "name": CLIENT_NAME, "version": CLIENT_VERSION },
            "capabilities": { "experimentalApi": true },
        });
        client.call(INITIALIZE, &parameters, budget)?;
        let initialized = json!({ "jsonrpc": JSON_RPC_VERSION, "method": INITIALIZED });
        client
            .socket
            .send(&initialized.to_string(), budget.deadline)
            .map_err(WebSocketError::from)?;
        Ok(client)
    }

    /// Adds the text to the native queue of the thread with the ID `thread` one time.
    pub(super) fn queue_add(
        &mut self,
        thread: &str,
        submission: &Submission,
        budget: &mut Budget,
    ) -> SubmitResult {
        let parameters = json!({
            "threadId": thread,
            "clientUserMessageId": submission.delivery,
            "input": [{ "type": "text", "text": submission.text }],
        });
        match self.request(QUEUE_ADD, &parameters, budget.deadline) {
            Ok(()) => match self.reply(budget) {
                Ok(_) => SubmitResult::Submitted,
                Err(ClientError::Refused) => SubmitResult::Rejected(RejectionReason::Refused),
                Err(_) => SubmitResult::Uncertain(UncertainReason::Unproven),
            },
            Err(error) => error.into(),
        }
    }

    /// Sends one request and gives the result object of its reply.
    pub(super) fn call(
        &mut self,
        method: &str,
        parameters: &Value,
        budget: &mut Budget,
    ) -> Result<Map<String, Value>, ClientError> {
        self.request(method, parameters, budget.deadline)
            .map_err(WebSocketError::from)?;
        self.reply(budget)
    }

    fn request(
        &mut self,
        method: &str,
        parameters: &Value,
        deadline: Deadline,
    ) -> Result<(), WriteError> {
        self.requests += 1;
        let request = json!({
            "jsonrpc": JSON_RPC_VERSION,
            "id": self.requests,
            "method": method,
            "params": parameters,
        });
        self.socket.send(&request.to_string(), deadline)
    }

    /// Reads until the reply to the last request. The server can send its own messages before it.
    fn reply(&self, budget: &mut Budget) -> Result<Map<String, Value>, ClientError> {
        let id = Value::from(self.requests);
        loop {
            let text = self.socket.receive(budget)?;
            match json_shape::parse(&text, REPLY_LIMITS)? {
                // A request of the server has an ID of its own.
                Message {
                    method: Some(_), ..
                } => {},
                message if message.id != id => {},
                Message { error: Some(_), .. } => return Err(ClientError::Refused),
                Message {
                    result: Value::Object(result),
                    ..
                } => return Ok(result),
                _ => return Err(ClientError::Form),
            }
        }
    }
}

/// One message of the server.
#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    id:     Value,
    method: Option<IgnoredAny>,
    #[serde(default)]
    result: Value,
    error:  Option<IgnoredAny>,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum ClientError {
    #[error(transparent)]
    Socket(#[from] WebSocketError),
    #[error(transparent)]
    Json(#[from] JsonError),
    #[error("the server refused the request")]
    Refused,
    #[error("the reply of the server is not in the known form")]
    Form,
}

impl From<ClientError> for RouteError {
    fn from(error: ClientError) -> Self {
        match error {
            ClientError::Socket(WebSocketError::Read(error)) => error.into(),
            ClientError::Socket(WebSocketError::Write(
                WriteError::NothingWritten(error) | WriteError::Partial(error),
            )) if error.kind() == ErrorKind::TimedOut => DeadlineError::Passed.into(),
            ClientError::Socket(WebSocketError::Refused) | ClientError::Refused => {
                Self::ServerRefused
            },
            error => Self::Read(Error::other(error)),
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::os::unix::net::UnixStream;

    use serde_json::Value;
    use serde_json::json;

    use super::ClientError;
    use super::INITIALIZE;
    use super::JSON_RPC_VERSION;
    use super::QUEUE_ADD;
    use crate::budget::tests;
    use crate::transport::RejectionReason;
    use crate::transport::Submission;
    use crate::transport::SubmitResult;
    use crate::transport::UncertainReason;
    use crate::transport::codex::constants::TEXT_FRAME;
    use crate::transport::codex::fixture;
    use crate::transport::codex::fixture::THREAD;

    const TEXT: &str = "one \"text\"\nof two lines";

    fn read(server: &mut UnixStream) -> Value {
        let (kind, text) = fixture::read_frame(server);
        assert_eq!(kind, TEXT_FRAME);
        serde_json::from_slice(&text).unwrap()
    }

    #[test]
    fn a_call_gets_the_reply_with_its_id() {
        let (client, mut server) = fixture::client(&[
            json!({ "method": "a/notification", "params": {} }),
            json!({ "id": 1, "result": { "userAgent": "a" } }),
            // A request of the server with the ID of the next request of the client.
            json!({ "id": 2, "method": "a/request", "params": {} }),
            json!({ "id": "2", "result": {} }),
            json!({ "id": 2, "result": { "b": 1 } }),
        ]);
        let parameters = json!({ "a": TEXT });
        let reply = client
            .unwrap()
            .call("a/call", &parameters, &mut tests::ample());
        assert_eq!(Value::from(reply.unwrap()), json!({ "b": 1 }));

        fixture::skip_request(&mut server);
        let initialize = read(&mut server);
        assert_eq!(initialize["method"], INITIALIZE);
        assert_eq!(
            initialize["params"]["capabilities"],
            json!({ "experimentalApi": true })
        );
        assert_eq!(
            read(&mut server),
            json!({ "jsonrpc": "2.0", "method": "initialized" })
        );
        assert_eq!(
            read(&mut server),
            json!({
                "jsonrpc": JSON_RPC_VERSION,
                "id": 2,
                "method": "a/call",
                "params": parameters,
            })
        );
    }

    #[test]
    fn one_request_holds_the_delivery_and_the_exact_text() {
        let (client, mut server) =
            fixture::client(&[fixture::started(), json!({ "id": 2, "result": {} })]);
        let submission = Submission::of(TEXT);
        let result = client
            .unwrap()
            .queue_add(THREAD, &submission, &mut tests::ample());
        assert_eq!(result, SubmitResult::Submitted);

        fixture::skip_request(&mut server);
        // The two messages of the start come first.
        for _ in 0..2 {
            read(&mut server);
        }
        assert_eq!(
            read(&mut server),
            json!({
                "jsonrpc": JSON_RPC_VERSION,
                "id": 2,
                "method": QUEUE_ADD,
                "params": {
                    "threadId": THREAD,
                    "clientUserMessageId": submission.delivery,
                    "input": [{ "type": "text", "text": TEXT }],
                },
            })
        );
    }

    #[test]
    fn a_reply_that_is_no_success_never_gives_submitted() {
        let refused = SubmitResult::Rejected(RejectionReason::Refused);
        let unproven = SubmitResult::Uncertain(UncertainReason::Unproven);
        for (reply, expected) in [
            (
                Some(json!({ "id": 2, "error": { "message": "a" } })),
                refused,
            ),
            (Some(json!({ "id": 2, "result": null })), unproven.clone()),
            (Some(json!([])), unproven.clone()),
            (None, unproven),
        ] {
            let mut messages = vec![fixture::started()];
            messages.extend(reply);
            let (client, _server) = fixture::client(&messages);
            let result =
                client
                    .unwrap()
                    .queue_add(THREAD, &Submission::of(TEXT), &mut tests::ample());
            assert_eq!(result, expected);
        }
    }

    #[test]
    fn a_server_that_closed_before_the_request_got_no_byte() {
        let (client, server) = fixture::client(&[fixture::started()]);
        drop(server);
        let result = client
            .unwrap()
            .queue_add(THREAD, &Submission::of(TEXT), &mut tests::ample());
        assert!(
            matches!(
                result,
                SubmitResult::Rejected(RejectionReason::NothingWritten(_))
            ),
            "{result:?}"
        );
    }

    #[test]
    fn a_server_that_refuses_the_start_gives_no_client() {
        let (client, _server) = fixture::client(&[json!({ "id": 1, "error": { "message": "a" } })]);
        assert!(matches!(client, Err(ClientError::Refused)));
    }
}
