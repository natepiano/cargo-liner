//! One connection to the socket of a Claude process, for one request.

use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Result as IoResult;
use std::io::Write;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use super::constants::REPLY_BYTES;
use super::constants::REPLY_TIMEOUT;
use super::constants::WRITE_BYTES;
use super::frame::Frame;
use super::live_session::LiveSession;
use crate::bounded;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::process;
use crate::process::ProcessError;
use crate::stream;
use crate::stream::TimedStream;

/// A connection whose other end is the process of a `LiveSession`.
#[derive(Debug)]
pub(super) struct VerifiedConnection {
    stream: UnixStream,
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

    /// Writes the request, ends the input of the process and reads its `Reply`.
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
                Err(error) if rest.len() == frame.bytes().len() => {
                    return WriteResult::NothingWritten(error);
                },
                Err(error) => return WriteResult::Partial(error),
            }
        }
        WriteResult::Complete {
            reply: self.read_reply(REPLY_TIMEOUT, budget),
        }
    }

    /// Ends the input of the process and reads its `Reply`. The read ends after `limit`, or at
    /// `Budget::deadline` when that is sooner.
    fn read_reply(&self, limit: Duration, budget: &mut Budget) -> Result<Vec<u8>, ReadError> {
        self.stream.shutdown(Shutdown::Write)?;
        let stream = TimedStream::new(&self.stream, budget.deadline.within(limit));
        bounded::read_capped(Reply::new(stream), REPLY_BYTES, budget)
    }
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

/// Whether the last byte that arrived ends the reply.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReplyEnd {
    Pending,
    Arrived,
}

/// The reply of the Claude process. It ends with its line end or with the stream, because the
/// process can keep its side open after the reply.
struct Reply<'stream> {
    stream: TimedStream<'stream>,
    end:    ReplyEnd,
}

impl<'stream> Reply<'stream> {
    const fn new(stream: TimedStream<'stream>) -> Self {
        Self {
            stream,
            end: ReplyEnd::Pending,
        }
    }
}

impl Read for Reply<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> IoResult<usize> {
        if self.end == ReplyEnd::Arrived {
            return Ok(0);
        }
        let count = self.stream.read(buffer)?;
        if buffer[..count].ends_with(b"\n") {
            self.end = ReplyEnd::Arrived;
        }
        Ok(count)
    }
}

fn require_same_process(session: &LiveSession, budget: &mut Budget) -> Result<(), ConnectionError> {
    if process::process_start(session.pid, budget)? == session.start {
        Ok(())
    } else {
        Err(ConnectionError::Replaced)
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::io::ErrorKind;
    use std::io::Read;
    use std::io::Write;
    use std::os::unix::net::UnixListener;
    use std::os::unix::net::UnixStream;
    use std::os::unix::process;
    use std::thread;
    use std::time::Duration;

    use serde_json::json;
    use tempfile::TempDir;

    use super::ConnectionError;
    use super::LiveSession;
    use super::REPLY_BYTES;
    use super::ReadError;
    use super::VerifiedConnection;
    use super::WRITE_BYTES;
    use super::WriteResult;
    use crate::budget::Deadline;
    use crate::budget::tests;
    use crate::process as system_process;
    use crate::process::Pid;
    use crate::transport::claude::fixture;
    use crate::transport::claude::fixture::Peer;

    /// More than the buffer of a socket.
    const LARGE_BYTES: usize = 2 * 1_048_576;
    const LETTER: &str = "a";
    const REPLY: &[u8] = b"accepted";
    const REPLY_LINE: &[u8] = b"accepted\n";
    const SOCKET: &str = "a.sock";
    const TEXT: &str = "text";

    /// A listener in the place of a Claude process, and the session that names it.
    struct Fixture {
        _folder:  TempDir,
        listener: UnixListener,
        session:  LiveSession,
    }

    impl Fixture {
        fn new() -> Self { Self::with_process(std::process::id()) }

        fn with_process(pid: u32) -> Self {
            let folder = TempDir::new().unwrap();
            let socket = folder.path().join(SOCKET);
            let listener = UnixListener::bind(&socket).unwrap();
            let pid = Pid::from(pid);
            let start = system_process::process_start(pid, &mut tests::ample()).unwrap();
            Self {
                _folder: folder,
                listener,
                session: LiveSession { pid, start, socket },
            }
        }

        fn connect(&self) -> Result<VerifiedConnection, ConnectionError> {
            VerifiedConnection::connect(&self.session, &mut tests::ample())
        }

        fn accept(&self) -> UnixStream { self.listener.accept().unwrap().0 }

        fn assert_no_connection(&self) {
            self.listener.set_nonblocking(true).unwrap();
            let error = self.listener.accept().unwrap_err();
            assert_eq!(error.kind(), ErrorKind::WouldBlock);
        }
    }

    fn received(mut stream: UnixStream) -> Vec<u8> {
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn a_verified_connection_carries_the_exact_request_one_time() {
        let fixture = Fixture::new();
        for text in [TEXT, &LETTER.repeat(3 * WRITE_BYTES)] {
            let frame = fixture::frame(text);
            let connection = fixture.connect().unwrap();
            let claude = Peer::start(fixture.accept(), |mut peer| {
                let mut bytes = Vec::new();
                peer.read_to_end(&mut bytes).unwrap();
                peer.write_all(REPLY).unwrap();
                bytes
            });
            let result = connection.write_once(&frame, &mut tests::ample());
            assert!(
                matches!(&result, WriteResult::Complete { reply: Ok(reply) } if reply == REPLY),
                "{result:?}"
            );
            assert_eq!(claude.join(), frame.bytes());
        }
        fixture.assert_no_connection();
    }

    #[test]
    fn a_reply_ends_with_its_line_also_on_an_open_connection() {
        let fixture = Fixture::new();
        let frame = fixture::frame(TEXT);
        let connection = fixture.connect().unwrap();
        // This end stays open until the end of the test.
        let mut claude = fixture.accept();
        claude.write_all(REPLY_LINE).unwrap();
        let result = connection.write_once(&frame, &mut tests::ample());
        assert!(
            matches!(&result, WriteResult::Complete { reply: Ok(reply) } if reply == REPLY_LINE),
            "{result:?}"
        );
        assert_eq!(received(claude), frame.bytes());
    }

    #[test]
    fn a_reply_that_does_not_come_ends_only_its_own_wait() {
        let fixture = Fixture::new();
        let connection = fixture.connect().unwrap();
        // This end stays open until the end of the test and sends nothing.
        let _claude = fixture.accept();
        let mut budget = tests::ample();
        let reply = connection.read_reply(Duration::ZERO, &mut budget);
        assert!(
            matches!(&reply, Err(ReadError::Io(error)) if error.kind() == ErrorKind::TimedOut),
            "{reply:?}"
        );
        assert!(budget.deadline.remaining().is_ok());
    }

    #[test]
    fn a_process_with_another_start_gets_no_connection() {
        let mut fixture = Fixture::new();
        fixture.session.start = serde_json::from_value(json!("1")).unwrap();
        assert!(matches!(fixture.connect(), Err(ConnectionError::Replaced)));
        fixture.assert_no_connection();
    }

    #[test]
    fn a_socket_of_another_process_gets_no_byte() {
        let fixture = Fixture::with_process(process::parent_id());
        assert!(matches!(fixture.connect(), Err(ConnectionError::OtherPeer)));
        assert_eq!(received(fixture.accept()), [] as [u8; 0]);
    }

    #[test]
    fn a_socket_without_a_listener_is_refused() {
        let Fixture {
            _folder,
            listener,
            session,
        } = Fixture::new();
        drop(listener);
        assert!(matches!(
            VerifiedConnection::connect(&session, &mut tests::ample()),
            Err(ConnectionError::Connect(_))
        ));
    }

    #[test]
    fn a_write_that_stops_before_its_first_byte_wrote_nothing() {
        let fixture = Fixture::new();
        let connection = fixture.connect().unwrap();
        drop(fixture.accept());
        assert!(matches!(
            connection.write_once(&fixture::frame(TEXT), &mut tests::ample()),
            WriteResult::NothingWritten(_)
        ));

        let connection = fixture.connect().unwrap();
        let mut late = tests::ample();
        late.deadline = Deadline::after(Duration::ZERO);
        assert!(matches!(
            connection.write_once(&fixture::frame(TEXT), &mut late),
            WriteResult::NothingWritten(error) if error.kind() == ErrorKind::TimedOut
        ));
        assert_eq!(received(fixture.accept()), [] as [u8; 0]);
    }

    #[test]
    fn a_write_that_stops_later_is_partial() {
        let fixture = Fixture::new();
        let connection = fixture.connect().unwrap();
        let peer = fixture.accept();
        let frame = fixture::frame(&LETTER.repeat(LARGE_BYTES));
        let mut byte = [0];
        let result = thread::scope(|scope| {
            // The end of the thread closes the only handle of this end, also during a write. `Peer`
            // keeps a second handle, and on macOS a `shutdown` alone does not wake the writer.
            scope.spawn(|| {
                let mut peer = peer;
                peer.read_exact(&mut byte).unwrap();
            });
            connection.write_once(&frame, &mut tests::ample())
        });
        assert!(
            matches!(
                &result,
                WriteResult::Partial(error)
                    if matches!(error.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset)
            ),
            "{result:?}"
        );
        assert_eq!(byte, frame.bytes()[..1]);
    }

    #[test]
    fn a_reply_that_is_too_large_does_not_change_the_write() {
        let fixture = Fixture::new();
        let frame = fixture::frame(TEXT);
        let connection = fixture.connect().unwrap();
        let claude = Peer::start(fixture.accept(), |mut peer| {
            let mut bytes = Vec::new();
            peer.read_to_end(&mut bytes).unwrap();
            // The reader can close the connection before the end of the reply.
            drop(peer.write_all(&vec![b'a'; REPLY_BYTES + 1]));
            bytes
        });
        assert!(matches!(
            connection.write_once(&frame, &mut tests::ample()),
            WriteResult::Complete {
                reply: Err(ReadError::TooLarge),
            }
        ));
        assert_eq!(claude.join(), frame.bytes());
    }
}
