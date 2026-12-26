//! The small part of HTTP/1.1 that the sender, the Courier and the hook check use.

use std::io::Read;
use std::io::Result as IoResult;
use std::io::Write;
use std::os::unix::net::UnixStream;

use super::constants::CONTENT_LENGTH;
use super::constants::HEAD_END;
use super::constants::MESSAGE_BYTES;
use super::constants::MESSAGE_CHUNK_BYTES;
use crate::bounded;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::stream::TimedStream;

/// One request or one reply.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct HttpMessage {
    /// The first line, without its line end.
    pub(super) start_line: String,
    pub(super) body:       Vec<u8>,
}

impl HttpMessage {
    /// Reads one message of at most `MESSAGE_BYTES`. The other end can keep the connection open.
    pub(super) fn read(stream: &UnixStream, budget: &mut Budget) -> Result<Self, HttpError> {
        Self::receive(TimedStream::new(stream, budget.deadline), &mut budget.reads)
    }

    fn receive(mut reader: impl Read, reads: &mut ReadAllowance) -> Result<Self, HttpError> {
        let mut incoming = IncomingMessage::default();
        loop {
            if let ParsedMessage::Complete(message) = incoming.read_from(&mut reader, reads)? {
                return Ok(message);
            }
        }
    }
}

/// The bytes of one message that arrived until now.
#[derive(Default)]
pub(super) struct IncomingMessage {
    bytes: Vec<u8>,
}

impl IncomingMessage {
    /// Reads from `reader` one time. A connection that is ready to read gives its bytes with no
    /// wait.
    pub(super) fn read_from(
        &mut self,
        mut reader: impl Read,
        reads: &mut ReadAllowance,
    ) -> Result<ParsedMessage, HttpError> {
        let free = MESSAGE_BYTES - self.bytes.len();
        if free == 0 {
            return Err(ReadError::TooLarge.into());
        }
        let mut chunk = [0; MESSAGE_CHUNK_BYTES];
        let length = MESSAGE_CHUNK_BYTES.min(free);
        let reservation = reads.reserve(length as u64).map_err(ReadError::from)?;
        let result = reader.read(&mut chunk[..length]);
        reads.settle(
            reservation,
            result.as_ref().map_or(0, |count| *count as u64),
        );
        let count = result.map_err(ReadError::Io)?;
        bounded::count_read(count);
        if count == 0 {
            return Err(HttpError::Incomplete);
        }
        self.bytes.extend_from_slice(&chunk[..count]);
        ParsedMessage::parse(&self.bytes)
    }
}

/// The message in the bytes that arrived.
pub(super) enum ParsedMessage {
    Complete(HttpMessage),
    /// The end of the message did not arrive.
    Incomplete,
}

impl ParsedMessage {
    fn parse(bytes: &[u8]) -> Result<Self, HttpError> {
        let Some(head_end) = bytes
            .windows(HEAD_END.len())
            .position(|window| window == HEAD_END)
        else {
            return Ok(Self::Incomplete);
        };
        let head = str::from_utf8(&bytes[..head_end]).map_err(|_| HttpError::Form)?;
        let body = &bytes[head_end + HEAD_END.len()..];
        let mut lines = head.split("\r\n");
        let start_line = lines.next().unwrap_or_default().to_owned();
        let declared = lines
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case(CONTENT_LENGTH))
            .map_or(Ok(0), |(_, length)| length.trim().parse())
            .map_err(|_| HttpError::Form)?;
        let length = bounded::check_length(declared, MESSAGE_BYTES as u64)?;
        Ok(body.get(..length).map_or(Self::Incomplete, |body| {
            Self::Complete(HttpMessage {
                start_line,
                body: body.to_vec(),
            })
        }))
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum HttpError {
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error("the HTTP message has no end")]
    Incomplete,
    #[error("the HTTP message is not in the known form")]
    Form,
}

/// Writes one message with a JSON body.
pub(super) fn write(
    stream: &UnixStream,
    start_line: &str,
    body: &[u8],
    deadline: Deadline,
) -> IoResult<()> {
    let mut message = format!(
        "{start_line}\r\nContent-Type: application/json\r\n{CONTENT_LENGTH}: {}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    message.extend_from_slice(body);
    TimedStream::new(stream, deadline).write_all(&message)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::io;
    use std::io::Read;

    use super::CONTENT_LENGTH;
    use super::HttpError;
    use super::HttpMessage;
    use super::MESSAGE_BYTES;
    use crate::bounded::ReadError;
    use crate::budget::tests;

    fn receive(reader: impl Read) -> Result<HttpMessage, HttpError> {
        HttpMessage::receive(reader, &mut tests::ample().reads)
    }

    #[test]
    fn a_message_ends_at_its_declared_length() {
        for (text, start_line, body) in [
            ("GET /a HTTP/1.1\r\nHost: b\r\n\r\n", "GET /a HTTP/1.1", ""),
            (
                "POST /a HTTP/1.1\r\ncontent-length:  2\r\n\r\n{}more",
                "POST /a HTTP/1.1",
                "{}",
            ),
        ] {
            let message = receive(text.as_bytes()).unwrap();
            assert_eq!(message.start_line, start_line);
            assert_eq!(message.body, body.as_bytes());
        }
    }

    #[test]
    fn a_message_without_an_end_or_above_the_limit_is_refused() {
        for text in ["GET /a", "POST /a\r\nContent-Length: 3\r\n\r\n{}"] {
            assert!(matches!(
                receive(text.as_bytes()),
                Err(HttpError::Incomplete)
            ));
        }
        assert!(matches!(
            receive(&b"POST /a\r\nContent-Length: -1\r\n\r\n"[..]),
            Err(HttpError::Form)
        ));
        let large = format!("POST /a\r\nContent-Length: {}\r\n\r\n", MESSAGE_BYTES + 1);
        // The body alone is in the limit.
        let head = format!("POST /a\r\n{CONTENT_LENGTH}: {MESSAGE_BYTES}\r\n\r\n");
        for result in [
            receive(io::repeat(b'a')),
            receive(large.as_bytes()),
            receive(head.as_bytes().chain(io::repeat(b'a'))),
        ] {
            assert!(matches!(result, Err(HttpError::Read(ReadError::TooLarge))));
        }
    }
}
