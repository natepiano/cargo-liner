//! Reads complete lines from the control socket.

use std::io;
use std::io::ErrorKind;
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::time::Instant;

use crate::constants::CONTROL_LINE_BYTES;
use crate::constants::CONTROL_READ_BUFFER_BYTES;

/// Read a line before the given deadline.
pub(super) fn read_line(mut stream: &UnixStream, deadline: Instant) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    let mut buffer = [0; CONTROL_READ_BUFFER_BYTES];
    while line.len() < CONTROL_LINE_BYTES {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(ErrorKind::TimedOut, "line deadline passed"));
        }
        stream.set_read_timeout(Some(remaining))?;
        let limit = buffer.len().min(CONTROL_LINE_BYTES - line.len());
        let count = match stream.read(&mut buffer[..limit]) {
            Ok(0) if line.is_empty() => return Ok(line),
            Ok(0) => return Err(io::Error::new(ErrorKind::UnexpectedEof, "incomplete line")),
            Ok(count) => count,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let bytes = &buffer[..count];
        if let Some(end) = bytes.iter().position(|&byte| byte == b'\n') {
            if Instant::now() >= deadline {
                return Err(io::Error::new(ErrorKind::TimedOut, "line deadline passed"));
            }
            line.extend_from_slice(&bytes[..=end]);
            return Ok(line);
        }
        line.extend_from_slice(bytes);
    }
    Err(io::Error::new(ErrorKind::InvalidData, "line is too long"))
}
