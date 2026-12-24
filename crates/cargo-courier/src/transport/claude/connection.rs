//! One connection to the socket of a Claude process, for one request.

use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Result as IoResult;
use std::io::Write;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;

use rustix::event;
use rustix::event::PollFd;
use rustix::event::PollFlags;
use rustix::event::Timespec;
use rustix::io;
use rustix::io::Errno;
use rustix::io::FdFlags;
use rustix::net;
use rustix::net::AddressFamily;
use rustix::net::SocketAddrUnix;
use rustix::net::SocketType;

use super::constants::REPLY_BYTES;
use super::constants::WRITE_BYTES;
use super::frame::Frame;
use super::session_record::LiveSession;
use crate::bounded;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::budget::Deadline;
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
    NothingWritten(Error),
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
        let stream = open(&session.socket).map_err(ConnectionError::Connect)?;
        if process::peer(&stream)? != session.pid {
            return Err(ConnectionError::OtherPeer);
        }
        require_same_process(session, budget)?;
        Ok(Self { stream })
    }

    /// Writes the request, ends the input of the process and reads its reply to the end.
    pub(super) fn write_once(self, frame: &Frame, budget: &mut Budget) -> WriteResult {
        let mut rest = frame.bytes();
        while !rest.is_empty() {
            match self.write_part(rest, &budget.deadline) {
                Ok(count) => rest = &rest[count..],
                Err(error) if rest.len() == frame.bytes().len() => {
                    return WriteResult::NothingWritten(error);
                },
                Err(error) => return WriteResult::Partial(error),
            }
        }
        let reply = self
            .stream
            .shutdown(Shutdown::Write)
            .map_err(ReadError::Io)
            .and_then(|()| {
                let reader = ReplyReader {
                    stream:   &self.stream,
                    deadline: budget.deadline,
                };
                bounded::read_capped(reader, REPLY_BYTES, budget)
            });
        WriteResult::Complete { reply }
    }

    fn write_part(&self, rest: &[u8], deadline: &Deadline) -> IoResult<usize> {
        let part = &rest[..rest.len().min(WRITE_BYTES)];
        match when_ready(&self.stream, PollFlags::OUT, deadline, |mut stream| {
            stream.write(part)
        })? {
            0 => Err(ErrorKind::WriteZero.into()),
            count => Ok(count),
        }
    }
}

/// Limits each read of a reply to the time that the attempt still has.
struct ReplyReader<'stream> {
    stream:   &'stream UnixStream,
    deadline: Deadline,
}

impl Read for ReplyReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> IoResult<usize> {
        when_ready(self.stream, PollFlags::IN, &self.deadline, |mut stream| {
            stream.read(buffer)
        })
    }
}

/// Repeats `transfer` until the socket is ready for it or the deadline passes.
///
/// The socket stays nonblocking, because macOS refuses a new timeout option after the other end
/// closed the connection, also when a reply is still there to read.
fn when_ready(
    stream: &UnixStream,
    ready: PollFlags,
    deadline: &Deadline,
    mut transfer: impl FnMut(&UnixStream) -> IoResult<usize>,
) -> IoResult<usize> {
    loop {
        let time_left = deadline
            .remaining()
            .map_err(|error| Error::new(ErrorKind::TimedOut, error))?;
        match transfer(stream) {
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                let time_left = Timespec::try_from(time_left).map_err(Error::other)?;
                match event::poll(&mut [PollFd::new(stream, ready)], Some(&time_left)) {
                    Ok(_) | Err(Errno::INTR) => {},
                    Err(error) => return Err(error.into()),
                }
            },
            Err(error) if error.kind() == ErrorKind::Interrupted => {},
            result => return result,
        }
    }
}

fn require_same_process(session: &LiveSession, budget: &mut Budget) -> Result<(), ConnectionError> {
    if process::process_start(session.pid, budget)? == session.start {
        Ok(())
    } else {
        Err(ConnectionError::Replaced)
    }
}

/// Connects without a wait. `UnixStream::connect` has no time limit, and it waits while the queue
/// of the listener is full.
fn open(path: &Path) -> IoResult<UnixStream> {
    let address = SocketAddrUnix::new(path)?;
    let socket = net::socket(AddressFamily::UNIX, SocketType::STREAM, None)?;
    io::fcntl_setfd(&socket, FdFlags::CLOEXEC)?;
    let stream = UnixStream::from(socket);
    stream.set_nonblocking(true)?;
    net::connect(&stream, &address)?;
    Ok(stream)
}
