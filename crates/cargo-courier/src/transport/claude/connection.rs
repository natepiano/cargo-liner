//! One connection to the socket of a Claude process, for one request.

use std::io::Error;
use std::io::ErrorKind;
use std::io::Write;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use super::constants::CLOSE_BYTES;
use super::constants::WRITE_BYTES;
use super::frame::Frame;
use super::live_session::LiveSession;
use crate::bounded;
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
        if process::peer(&stream)? != session.process.pid {
            return Err(ConnectionError::OtherPeer);
        }
        require_same_process(session, budget)?;
        Ok(Self { stream })
    }

    /// Writes the request, ends the input of the process and waits for the close of its side. The
    /// wait ends after `close_wait`, or at `Budget::deadline` when that is sooner. It never changes
    /// the result.
    pub(super) fn write_once(
        self,
        frame: &Frame,
        close_wait: Duration,
        budget: &mut Budget,
    ) -> WriteResult {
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
        self.wait_for_close(close_wait, budget);
        WriteResult::Complete
    }

    /// Ends the input of the process, and waits until the process closes its side or sends more
    /// than `CLOSE_BYTES`. The bytes have no meaning.
    fn wait_for_close(&self, limit: Duration, budget: &mut Budget) {
        if self.stream.shutdown(Shutdown::Write).is_ok() {
            let stream = TimedStream::new(&self.stream, budget.deadline.within(limit));
            let _ = bounded::read_capped(stream, CLOSE_BYTES, budget);
        }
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
    /// The socket took each byte. It also takes them for a process that does not read, so this does
    /// not prove an arrival.
    Complete,
    /// Proof that no byte left this process.
    NothingWritten(Error),
    /// The socket took some of the bytes, so the write is possible.
    Partial(Error),
}

fn require_same_process(session: &LiveSession, budget: &mut Budget) -> Result<(), ConnectionError> {
    if process::process_start(session.process.pid, budget)? == session.process.start {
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

    use super::CLOSE_BYTES;
    use super::ConnectionError;
    use super::LiveSession;
    use super::VerifiedConnection;
    use super::WRITE_BYTES;
    use super::WriteResult;
    use crate::budget::Deadline;
    use crate::budget::tests;
    use crate::process as system_process;
    use crate::process::Pid;
    use crate::process::ProcessIdentity;
    use crate::transport::claude::fixture;
    use crate::transport::claude::fixture::Peer;

    /// More than the buffer of a socket.
    const LARGE_BYTES: usize = 2 * 1_048_576;
    const LETTER: &str = "a";
    /// Only a defect makes a test wait this long for the close of a connection.
    const LONG_WAIT: Duration = Duration::from_secs(30);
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
                session: LiveSession {
                    process: ProcessIdentity { pid, start },
                    socket,
                },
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
                bytes
            });
            let result = connection.write_once(&frame, LONG_WAIT, &mut tests::ample());
            assert!(matches!(result, WriteResult::Complete), "{result:?}");
            assert_eq!(claude.join(), frame.bytes());
        }
        fixture.assert_no_connection();
    }

    #[test]
    fn a_complete_write_does_not_wait_for_the_recipient() {
        let fixture = Fixture::new();
        let frame = fixture::frame(TEXT);
        let connection = fixture.connect().unwrap();
        // This end stays open until the end of the test and sends nothing.
        let claude = fixture.accept();
        let mut budget = tests::ample();
        let result = connection.write_once(&frame, Duration::ZERO, &mut budget);
        assert!(matches!(result, WriteResult::Complete), "{result:?}");
        assert!(budget.deadline.remaining().is_ok());
        assert_eq!(received(claude), frame.bytes());
    }

    #[test]
    fn a_process_with_another_start_gets_no_connection() {
        let mut fixture = Fixture::new();
        fixture.session.process.start = serde_json::from_value(json!("1")).unwrap();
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
            connection.write_once(&fixture::frame(TEXT), LONG_WAIT, &mut tests::ample()),
            WriteResult::NothingWritten(_)
        ));

        let connection = fixture.connect().unwrap();
        let mut late = tests::ample();
        late.deadline = Deadline::after(Duration::ZERO);
        assert!(matches!(
            connection.write_once(&fixture::frame(TEXT), LONG_WAIT, &mut late),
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
            connection.write_once(&frame, LONG_WAIT, &mut tests::ample())
        });
        // macOS gives `NotConnected` when the close comes during a write.
        assert!(
            matches!(
                &result,
                WriteResult::Partial(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::NotConnected
                    )
            ),
            "{result:?}"
        );
        assert_eq!(byte, frame.bytes()[..1]);
    }

    #[test]
    fn a_recipient_that_sends_bytes_does_not_change_the_write() {
        let fixture = Fixture::new();
        let frame = fixture::frame(TEXT);
        for count in [1, CLOSE_BYTES + 1] {
            let connection = fixture.connect().unwrap();
            let claude = Peer::start(fixture.accept(), move |mut peer| {
                let mut bytes = Vec::new();
                peer.read_to_end(&mut bytes).unwrap();
                // The other end can close the connection before the last byte.
                drop(peer.write_all(&vec![b'a'; count]));
                bytes
            });
            let result = connection.write_once(&frame, LONG_WAIT, &mut tests::ample());
            assert!(matches!(result, WriteResult::Complete), "{result:?}");
            assert_eq!(claude.join(), frame.bytes());
        }
    }
}
