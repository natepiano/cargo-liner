//! One connection to the socket of a Claude process, for one request.

use std::io::Error;
use std::io::ErrorKind;
use std::io::Write;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;

use super::constants::REPLY_BYTES;
use super::constants::WRITE_BYTES;
use super::frame::Frame;
use super::session_record::LiveSession;
use super::stream;
use super::stream::TimedStream;
use crate::bounded;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::process;
use crate::process::ProcessError;

/// A connection whose other end is the process of a `LiveSession`.
#[derive(Debug)]
pub(super) struct VerifiedConnection {
    stream: UnixStream,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum ConnectionError {
    #[error(transparent)]
    Process(#[from] ProcessError),
    #[error("another process has the ID of the Claude process now")]
    Replaced,
    #[error("the socket of the Claude process does not accept a connection")]
    Connect(#[source] Error),
    #[error("another process holds the socket of the Claude process")]
    OtherPeer,
}

/// What is known about the bytes of a `Frame` after `VerifiedConnection::write_once`.
#[derive(Debug)]
pub(super) enum WriteResult {
    /// The socket took each byte. A reply that is absent or not readable does not change that.
    Complete { reply: Result<Vec<u8>, ReadError> },
    /// Proof that no byte left this process.
    NothingWritten,
    /// The socket took some of the bytes, so the write is possible.
    Partial(Error),
}

impl VerifiedConnection {
    /// Checks the start of the process before and after the connection, because another process
    /// can get the `Pid` between them. No byte is written.
    pub(super) fn connect(
        session: &LiveSession,
        budget: &mut Budget,
    ) -> Result<Self, ConnectionError> {
        require_same_process(session, budget)?;
        let stream = stream::connect(&session.socket).map_err(ConnectionError::Connect)?;
        if process::peer(&stream)? != session.pid {
            return Err(ConnectionError::OtherPeer);
        }
        require_same_process(session, budget)?;
        Ok(Self { stream })
    }

    /// Writes the request, ends the input of the process and reads its reply to the end.
    pub(super) fn write_once(self, frame: &Frame, budget: &mut Budget) -> WriteResult {
        let mut stream = TimedStream::new(&self.stream, budget.deadline);
        let mut rest = frame.bytes();
        while !rest.is_empty() {
            let written = match stream.write(&rest[..rest.len().min(WRITE_BYTES)]) {
                Ok(0) => Err(ErrorKind::WriteZero.into()),
                result => result,
            };
            match written {
                Ok(count) => rest = &rest[count..],
                Err(_) if rest.len() == frame.bytes().len() => {
                    return WriteResult::NothingWritten;
                },
                Err(error) => return WriteResult::Partial(error),
            }
        }
        let reply = self
            .stream
            .shutdown(Shutdown::Write)
            .map_err(ReadError::Io)
            .and_then(|()| bounded::read_capped(stream, REPLY_BYTES, budget));
        WriteResult::Complete { reply }
    }
}

fn require_same_process(session: &LiveSession, budget: &mut Budget) -> Result<(), ConnectionError> {
    if process::process_start(session.pid, budget)? == session.start {
        Ok(())
    } else {
        Err(ConnectionError::Replaced)
    }
}
