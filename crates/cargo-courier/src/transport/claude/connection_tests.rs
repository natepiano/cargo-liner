//! Connections to a listener of the test process.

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

use super::connection::ConnectionError;
use super::connection::VerifiedConnection;
use super::connection::WriteResult;
use super::constants::REPLY_BYTES;
use super::constants::WRITE_BYTES;
use super::frame::Frame;
use super::session_record::LiveSession;
use crate::bounded::ReadError;
use crate::budget::Deadline;
use crate::budget::tests;
use crate::process as system_process;
use crate::process::Pid;

const REPLY: &[u8] = b"accepted";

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
        let socket = folder.path().join("a.sock");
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

fn frame(text: &str) -> Frame {
    let row = json!({
        "type": "user",
        "priority": "next",
        "message": {
            "role": "user",
            "content": format!("<cross-session-message>\n{text}\n</cross-session-message>"),
        },
    });
    let request = format!("{row}\n");
    Frame::parse(request.as_bytes(), request.len()).unwrap()
}

fn received(mut stream: UnixStream) -> Vec<u8> {
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).unwrap();
    bytes
}

#[test]
fn a_verified_connection_carries_the_exact_request_one_time() {
    let fixture = Fixture::new();
    for text in ["text", &"a".repeat(3 * WRITE_BYTES)] {
        let frame = frame(text);
        let connection = fixture.connect().unwrap();
        let mut peer = fixture.accept();
        let claude = thread::spawn(move || {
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
        assert_eq!(claude.join().unwrap(), frame.bytes());
    }
    fixture.assert_no_connection();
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
        connection.write_once(&frame("text"), &mut tests::ample()),
        WriteResult::NothingWritten(_)
    ));

    let connection = fixture.connect().unwrap();
    let mut late = tests::ample();
    late.deadline = Deadline::after(Duration::ZERO);
    assert!(matches!(
        connection.write_once(&frame("text"), &mut late),
        WriteResult::NothingWritten(error) if error.kind() == ErrorKind::TimedOut
    ));
    assert_eq!(received(fixture.accept()), [] as [u8; 0]);
}

#[test]
fn a_write_that_stops_later_is_partial() {
    let fixture = Fixture::new();
    let connection = fixture.connect().unwrap();
    let mut peer = fixture.accept();
    let claude = thread::spawn(move || peer.read_exact(&mut [0]).unwrap());
    // The request is larger than the buffer of the socket.
    let result = connection.write_once(&frame(&"a".repeat(2 * 1_048_576)), &mut tests::ample());
    assert!(
        matches!(
            &result,
            WriteResult::Partial(error)
                if matches!(error.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset)
        ),
        "{result:?}"
    );
    claude.join().unwrap();
}

#[test]
fn a_reply_that_is_too_large_does_not_change_the_write() {
    let fixture = Fixture::new();
    let frame = frame("text");
    let connection = fixture.connect().unwrap();
    let mut peer = fixture.accept();
    let claude = thread::spawn(move || {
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
    assert_eq!(claude.join().unwrap(), frame.bytes());
}
