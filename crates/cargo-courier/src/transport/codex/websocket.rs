//! The small part of the WebSocket protocol that the control socket of a Codex server uses.

use std::io::ErrorKind;
use std::os::unix::net::UnixStream;

use super::constants::CLOSE_FRAME;
use super::constants::HANDSHAKE_BYTES;
use super::constants::MASK;
use super::constants::MASKED;
use super::constants::MESSAGE_BYTES;
use super::constants::PING_FRAME;
use super::constants::PONG_FRAME;
use super::constants::SHORT_LENGTH;
use super::constants::SWITCHING_PROTOCOLS;
use super::constants::TEXT_FRAME;
use super::constants::UPGRADE_REQUEST;
use super::constants::WIDE_LENGTH;
use crate::bounded;
use crate::bounded::CountedReadError;
use crate::bounded::CountedReader;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::DeadlineError;
use crate::constants::HEAD_END;
use crate::stream::TimedStream;
use crate::stream::WriteError;

/// A connection that the server changed to the WebSocket protocol.
#[derive(Debug)]
pub(super) struct WebSocket {
    stream: UnixStream,
}

impl WebSocket {
    /// Asks the server at the other end of `stream` for the WebSocket protocol.
    pub(super) fn open(stream: UnixStream, budget: &mut Budget) -> Result<Self, WebSocketError> {
        let socket = Self { stream };
        let written =
            TimedStream::new(&socket.stream, budget.deadline).write_message(UPGRADE_REQUEST);
        if let Err(error) = written {
            // The server can send a refusal and close before the client writes.
            let (WriteError::NothingWritten(cause) | WriteError::Partial(cause)) = &error;
            if cause.kind() == ErrorKind::BrokenPipe
                && matches!(socket.check_upgrade(budget), Err(WebSocketError::Refused))
            {
                return Err(WebSocketError::Refused);
            }
            return Err(error.into());
        }
        socket.check_upgrade(budget)?;
        Ok(socket)
    }

    fn check_upgrade(&self, budget: &mut Budget) -> Result<(), WebSocketError> {
        let mut head = Vec::new();
        while !head.ends_with(HEAD_END) {
            if head.len() == HANDSHAKE_BYTES {
                return Err(ReadError::TooLarge.into());
            }
            // One byte at a time, because the next byte can be the start of a frame.
            let [byte] = self.read_array(budget)?;
            head.push(byte);
        }
        if head.starts_with(SWITCHING_PROTOCOLS) {
            Ok(())
        } else {
            Err(WebSocketError::Refused)
        }
    }

    /// Writes one text message. The error says whether a byte left.
    pub(super) fn send(&self, text: &str, deadline: Deadline) -> Result<(), WriteError> {
        self.write_frame(TEXT_FRAME, text.as_bytes(), deadline)
    }

    /// Reads the next text message and answers each ping before it.
    pub(super) fn receive(&self, budget: &mut Budget) -> Result<Vec<u8>, WebSocketError> {
        loop {
            let [kind, length] = self.read_array(budget)?;
            let declared = match length {
                // Only a text can have one of the long forms.
                SHORT_LENGTH | WIDE_LENGTH if kind != TEXT_FRAME => {
                    return Err(WebSocketError::Form);
                },
                SHORT_LENGTH => u16::from_be_bytes(self.read_array(budget)?).into(),
                WIDE_LENGTH => u64::from_be_bytes(self.read_array(budget)?),
                length if length < SHORT_LENGTH => length.into(),
                // Only a client uses a mask.
                _ => return Err(WebSocketError::Form),
            };
            let mut payload = vec![0; bounded::check_length(declared, MESSAGE_BYTES as u64)?];
            self.read_exact(&mut payload, budget)?;
            match kind {
                TEXT_FRAME => return Ok(payload),
                PING_FRAME => self.write_frame(PONG_FRAME, &payload, budget.deadline)?,
                PONG_FRAME => {},
                CLOSE_FRAME => return Err(WebSocketError::Closed),
                _ => return Err(WebSocketError::Form),
            }
        }
    }

    fn write_frame(&self, kind: u8, payload: &[u8], deadline: Deadline) -> Result<(), WriteError> {
        let mut frame = vec![kind];
        match (u8::try_from(payload.len()), u16::try_from(payload.len())) {
            (Ok(length), _) if length < SHORT_LENGTH => frame.push(MASKED | length),
            (_, Ok(length)) => {
                frame.push(MASKED | SHORT_LENGTH);
                frame.extend(length.to_be_bytes());
            },
            _ => {
                frame.push(MASKED | WIDE_LENGTH);
                frame.extend((payload.len() as u64).to_be_bytes());
            },
        }
        frame.extend(MASK);
        frame.extend(
            payload
                .iter()
                .zip(MASK.iter().cycle())
                .map(|(byte, mask)| byte ^ mask),
        );
        TimedStream::new(&self.stream, deadline).write_message(&frame)
    }

    fn read_array<const LENGTH: usize>(
        &self,
        budget: &mut Budget,
    ) -> Result<[u8; LENGTH], WebSocketError> {
        let mut bytes = [0; LENGTH];
        self.read_exact(&mut bytes, budget)?;
        Ok(bytes)
    }

    fn read_exact(&self, buffer: &mut [u8], budget: &mut Budget) -> Result<(), WebSocketError> {
        let stream = TimedStream::new(&self.stream, budget.deadline);
        let mut reader = CountedReader::new(stream, budget);
        let mut filled = 0;
        while filled < buffer.len() {
            match reader
                .read(&mut buffer[filled..])
                .map_err(|error| match error {
                    CountedReadError::Io(error) if error.kind() == ErrorKind::TimedOut => {
                        DeadlineError::Passed.into()
                    },
                    error => ReadError::from(error),
                })? {
                0 => return Err(WebSocketError::Closed),
                count => filled += count,
            }
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum WebSocketError {
    #[error(transparent)]
    Write(#[from] WriteError),
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error("the server closed the connection")]
    Closed,
    #[error("the server does not accept a WebSocket")]
    Refused,
    #[error("the server sent a WebSocket frame in an unknown form")]
    Form,
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::io;
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    use std::thread;

    use super::CLOSE_FRAME;
    use super::HANDSHAKE_BYTES;
    use super::MASKED;
    use super::PING_FRAME;
    use super::PONG_FRAME;
    use super::SHORT_LENGTH;
    use super::TEXT_FRAME;
    use super::UPGRADE_REQUEST;
    use super::WIDE_LENGTH;
    use super::WebSocket;
    use super::WebSocketError;
    use crate::bounded::ReadError;
    use crate::budget::ReadAllowance;
    use crate::budget::tests;
    use crate::stream::WriteError;
    use crate::transport::RouteError;
    use crate::transport::codex::client::ClientError;
    use crate::transport::codex::fixture;
    use crate::transport::codex::fixture::ACCEPTED;

    /// The result of the first `receive` when the server sends `frames`, and the end of the server.
    fn receive(frames: &[u8]) -> (Result<Vec<u8>, WebSocketError>, UnixStream) {
        let (client, server) = fixture::connection(&[ACCEPTED, frames].concat());
        let mut budget = tests::ample();
        let socket = WebSocket::open(client, &mut budget).unwrap();
        (socket.receive(&mut budget), server)
    }

    #[test]
    fn a_text_of_each_length_arrives_with_a_mask() {
        let short = usize::from(SHORT_LENGTH);
        for length in [0, short - 1, short, 5_000, usize::from(u16::MAX) + 1] {
            let text = "a".repeat(length);
            let (client, mut server) = fixture::connection(ACCEPTED);
            let mut budget = tests::ample();
            let socket = WebSocket::open(client, &mut budget).unwrap();
            thread::scope(|scope| {
                let server = scope.spawn(|| {
                    let mut request = vec![0; UPGRADE_REQUEST.len()];
                    server.read_exact(&mut request).unwrap();
                    assert_eq!(request, UPGRADE_REQUEST);
                    fixture::read_frame(&mut server)
                });
                socket.send(&text, budget.deadline).unwrap();
                assert_eq!(server.join().unwrap(), (TEXT_FRAME, text.into_bytes()));
            });
        }
    }

    #[test]
    fn a_ping_gets_its_answer_before_the_next_text() {
        let frames = [
            fixture::frame(PONG_FRAME, b""),
            fixture::frame(PING_FRAME, b"b"),
            fixture::frame(TEXT_FRAME, &[b'a'; 200]),
        ];
        let (text, mut server) = receive(&frames.concat());
        assert_eq!(text.unwrap(), [b'a'; 200]);
        fixture::skip_request(&mut server);
        assert_eq!(
            fixture::read_frame(&mut server),
            (PONG_FRAME, b"b".to_vec())
        );
    }

    #[test]
    fn a_declared_length_above_the_limit_stops_after_the_header() {
        let mut header = vec![TEXT_FRAME, WIDE_LENGTH];
        header.extend(1_260_000_000_u64.to_be_bytes());
        let (client, _server) = fixture::connection(&[ACCEPTED, &header, b"more"].concat());
        let mut budget = tests::ample();
        let socket = WebSocket::open(client, &mut budget).unwrap();
        let error = socket.receive(&mut budget).unwrap_err();
        assert!(
            matches!(error, WebSocketError::Read(ReadError::TooLarge)),
            "{error:?}"
        );
        assert_eq!(budget.reads.used(), (ACCEPTED.len() + header.len()) as u64);
    }

    #[test]
    fn an_end_and_an_unknown_frame_give_no_text() {
        for frames in [&[] as &[u8], &[TEXT_FRAME, 2, b'a'], &[CLOSE_FRAME, 0]] {
            let (result, _server) = receive(frames);
            assert!(matches!(result, Err(WebSocketError::Closed)), "{result:?}");
        }
        // A part of a message, a frame with bytes, a frame with a mask, and a ping that is too
        // long.
        for frames in [
            [0x01, 0],
            [0x82, 0],
            [TEXT_FRAME, MASKED],
            [PING_FRAME, SHORT_LENGTH],
        ] {
            let (result, _server) = receive(&frames);
            assert!(matches!(result, Err(WebSocketError::Form)), "{result:?}");
        }
    }

    #[test]
    fn a_refusal_before_the_upgrade_write_reaches_the_route() {
        let (client, server) = fixture::connection(b"HTTP/1.1 403 Forbidden\r\n\r\n");
        drop(server);
        let error = WebSocket::open(client, &mut tests::ample()).unwrap_err();
        assert!(matches!(error, WebSocketError::Refused), "{error:?}");
        let route = RouteError::from(ClientError::from(error));
        assert!(matches!(route, RouteError::ServerRefused), "{route:?}");
    }

    #[test]
    fn a_broken_pipe_without_a_complete_refusal_keeps_the_write_error() {
        let refusal: &[u8] = b"HTTP/1.1 403 Forbidden\r\n\r\n";
        for (reply, allowance) in [
            (b"".as_slice(), u64::MAX),
            (b"HTTP/1.1 403 Forbidden\r\n", u64::MAX),
            (ACCEPTED, u64::MAX),
            (refusal, refusal.len() as u64 - 1),
        ] {
            let (client, server) = fixture::connection(reply);
            drop(server);
            let mut budget = tests::ample();
            budget.reads = ReadAllowance::new(allowance);
            let error = WebSocket::open(client, &mut budget).unwrap_err();
            assert!(
                matches!(
                    &error,
                    WebSocketError::Write(WriteError::NothingWritten(cause))
                        if cause.kind() == io::ErrorKind::BrokenPipe
                ),
                "{reply:?} {allowance} {error:?}"
            );
        }
    }

    #[test]
    fn a_server_that_does_not_accept_is_refused() {
        let (client, _server) = fixture::connection(b"HTTP/1.1 403 Forbidden\r\n\r\n");
        let error = WebSocket::open(client, &mut tests::ample()).unwrap_err();
        assert!(matches!(error, WebSocketError::Refused), "{error:?}");

        let (client, mut server) = fixture::connection(b"");
        thread::scope(|scope| {
            // The server stays open until the client writes `UPGRADE_REQUEST` and reads
            // `HANDSHAKE_BYTES`.
            scope.spawn(|| {
                let input = &mut io::repeat(b'a').take(2 * HANDSHAKE_BYTES as u64);
                // The client closes the connection at its limit.
                drop(io::copy(input, &mut server));
            });
            let mut budget = tests::ample();
            let error = WebSocket::open(client, &mut budget).unwrap_err();
            assert!(
                matches!(error, WebSocketError::Read(ReadError::TooLarge)),
                "{error:?}"
            );
            assert_eq!(budget.reads.used(), HANDSHAKE_BYTES as u64);
        });
    }
}
