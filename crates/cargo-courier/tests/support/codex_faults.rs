//! The Codex responses that test a failure or a missing receipt.

use std::fs;
use std::io;
use std::io::Read;
use std::io::Seek;
use std::io::Write;
use std::mem;
use std::net::Shutdown;
use std::ops::ControlFlow;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;

use rustix::process;
use rustix::process::Pid;
use rustix::process::Signal;
use rustix::process::WaitId;
use rustix::process::WaitIdOptions;
use serde_json::Value;
use serde_json::json;

use super::codex_server;
use super::codex_server::CodexServer;
use super::codex_server::QUEUE_ADD;
use super::codex_server::TEXT_FRAME;
use super::codex_server::WIDE_LENGTH;

const LARGE_REPLY_BYTES: u64 = 1_260_000_000;

#[derive(Default)]
enum ClientState {
    #[default]
    Idle,
    Running(Pid),
    RepliedAndClosed,
}

/// Only the child of this command can receive a signal.
#[derive(Clone, Default)]
pub(crate) struct TestClient(Arc<Mutex<ClientState>>);

struct ResumeClientOnDrop(Pid);

/// The response to a test request.
pub(crate) enum Behavior {
    Complete(PathBuf),
    /// Accepts the message without proof of a read.
    Queue(PathBuf),
    #[cfg(target_os = "linux")]
    SwitchThread(Box<dyn Fn() -> io::Result<()> + Send>),
    Refuse,
    /// After the proof connection, stop the client during the reply to `initialize`.
    /// Close both handles before the client can write `initialized`.
    CloseBeforeRequest(TestClient),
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
        if let Self::CloseBeforeRequest(client) = self {
            return CodexServer::start_with_handler(
                socket,
                codex_server::Behavior::Accept,
                threads,
                move |mut stream, earlier, request, answer, close_copy| {
                    if earlier == 0 {
                        codex_server::write_reply(&mut stream, request, answer)?;
                        return Ok(ControlFlow::Continue(stream));
                    }
                    close_copy();
                    client.reply_and_close(stream, request, answer)?;
                    Ok(ControlFlow::Break(()))
                },
            );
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
        match (method, self, earlier) {
            #[cfg(target_os = "linux")]
            ("initialize", Self::SwitchThread(change), 1) => change()?,
            ("initialize", Self::RefuseExperimental, _)
                if request["params"]["capabilities"]["experimentalApi"] == true =>
            {
                return refused(stream, request);
            },
            (QUEUE_ADD, Self::Refuse, _) => return refused(stream, request),
            (QUEUE_ADD, Self::CloseAfterRequest(_), _) => return stream.shutdown(Shutdown::Both),
            (QUEUE_ADD, Self::DeclareLargeReply(_), _) => {
                stream.write_all(&[TEXT_FRAME, WIDE_LENGTH])?;
                return stream.write_all(&LARGE_REPLY_BYTES.to_be_bytes());
            },
            _ => {},
        }
        codex_server::write_reply(stream, request, answer)
    }
}

impl TestClient {
    pub(crate) fn output(&self, command: &mut Command) -> io::Result<Output> {
        let mut errors = tempfile::tempfile()?;
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(errors.try_clone()?);
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut child = command.spawn()?;
        *state = ClientState::Running(Pid::from_child(&child));
        drop(state);

        // Drain stdout before the wait. The system cannot reuse the PID until the wait.
        let mut stdout = Vec::new();
        let read = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))
            .and_then(|mut pipe| pipe.read_to_end(&mut stdout));
        let outcome = mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner));
        let status = child.wait()?;
        read?;
        if !matches!(outcome, ClientState::RepliedAndClosed) {
            return Err(io::Error::other("incomplete stop, reply or close"));
        }
        let mut stderr = Vec::new();
        errors.rewind()?;
        errors.read_to_end(&mut stderr)?;
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }

    fn reply_and_close(
        &self,
        stream: UnixStream,
        request: &Value,
        answer: Value,
    ) -> io::Result<()> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let ClientState::Running(pid) = mem::take(&mut *state) else {
            return Err(io::ErrorKind::NotConnected.into());
        };
        process::kill_process(pid, Signal::STOP)?;
        let resume = ResumeClientOnDrop(pid);
        let mut stream = stream;
        let options = WaitIdOptions::STOPPED | WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
        if !process::waitid(WaitId::Pid(pid), options)?.is_some_and(|status| status.stopped()) {
            return Err(io::Error::other("the client did not stop"));
        }
        codex_server::write_reply(&mut stream, request, answer)?;
        drop(stream);
        *state = ClientState::RepliedAndClosed;
        drop(resume);
        drop(state);
        Ok(())
    }
}

impl Drop for ResumeClientOnDrop {
    fn drop(&mut self) { let _ = process::kill_process(self.0, Signal::CONT); }
}

fn refused(stream: &mut UnixStream, request: &Value) -> io::Result<()> {
    let answer = json!({ "error": { "code": -32_600, "message": "refused" } });
    codex_server::write_reply(stream, request, answer)
}
