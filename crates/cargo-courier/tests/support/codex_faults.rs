//! The Codex responses that test a failure or a missing receipt.

use std::fs;
use std::io;
use std::io::Write;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::path::PathBuf;

use serde_json::Value;
use serde_json::json;

use super::codex_server;
use super::codex_server::CodexServer;
use super::codex_server::QUEUE_ADD;
use super::codex_server::TEXT_FRAME;
use super::codex_server::WIDE_LENGTH;

const LARGE_REPLY_BYTES: u64 = 1_260_000_000;

/// The response to a test request.
pub(crate) enum Behavior {
    Complete(PathBuf),
    /// Accepts the message without proof of a read.
    Queue(PathBuf),
    #[cfg(target_os = "linux")]
    SwitchThread(Box<dyn Fn() -> io::Result<()> + Send>),
    Refuse,
    /// Reads nothing after `initialize` of each connection after the first one, and closes it. The
    /// program proves its route with the first connection, so no request can arrive.
    CloseBeforeRequest,
    /// Reads the request and closes the connection with no reply.
    CloseAfterRequest(PathBuf),
    /// Sends the header of a reply that is much too large.
    DeclareLargeReply(PathBuf),
    /// Refuses `initialize` with `experimentalApi`.
    RefuseExperimental,
}

impl Behavior {
    pub(crate) fn start(self, socket: &Path, threads: &[&str]) -> io::Result<CodexServer> {
        if let Self::Complete(path) = self {
            return CodexServer::start(socket, codex_server::Behavior::Complete(path), threads);
        }
        CodexServer::start_with(
            socket,
            codex_server::Behavior::Accept,
            threads,
            move |stream, earlier, request, answer| self.reply(stream, earlier, request, answer),
        )
    }

    fn reply(
        &self,
        stream: &mut UnixStream,
        earlier: usize,
        request: &Value,
        answer: Value,
    ) -> io::Result<()> {
        let method = request["method"].as_str().unwrap_or_default();
        if method == QUEUE_ADD
            && let Self::Queue(path) | Self::CloseAfterRequest(path) | Self::DeclareLargeReply(path) =
                self
        {
            // Keep the original file for a later proof. Stop the current check.
            fs::rename(path, path.with_extension("original"))?;
            fs::write(path, b"")?;
        }
        match (method, self) {
            #[cfg(target_os = "linux")]
            ("initialize", Self::SwitchThread(change)) if earlier == 1 => change()?,
            ("initialize", Self::RefuseExperimental)
                if request["params"]["capabilities"]["experimentalApi"] == true =>
            {
                return refused(stream, request);
            },
            (QUEUE_ADD, Self::Refuse) => return refused(stream, request),
            (QUEUE_ADD, Self::CloseAfterRequest(_)) => return stream.shutdown(Shutdown::Both),
            (QUEUE_ADD, Self::DeclareLargeReply(_)) => {
                stream.write_all(&[TEXT_FRAME, WIDE_LENGTH])?;
                return stream.write_all(&LARGE_REPLY_BYTES.to_be_bytes());
            },
            (_, Self::CloseBeforeRequest) if earlier > 0 => {
                stream.shutdown(Shutdown::Read)?;
            },
            _ => {},
        }
        codex_server::write_reply(stream, request, answer)
    }
}

fn refused(stream: &mut UnixStream, request: &Value) -> io::Result<()> {
    let answer = json!({ "error": { "code": -32_600, "message": "refused" } });
    codex_server::write_reply(stream, request, answer)
}
