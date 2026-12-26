//! The server end of a connection for the tests of this module.

use std::fs;
use std::io::Read;
use std::io::Write;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;

use serde_json::Value;
use serde_json::json;

use super::client::Client;
use super::client::ClientError;
use super::constants::MASK;
use super::constants::MASKED;
use super::constants::SHORT_LENGTH;
use super::constants::TEXT_FRAME;
use super::constants::UPGRADE_REQUEST;
use super::constants::WIDE_LENGTH;
use crate::budget::tests;

/// The reply of a server that accepts a WebSocket.
pub(super) const ACCEPTED: &[u8] = b"HTTP/1.1 101 Switching Protocols\r\n\r\n";
pub(super) const THREAD: &str = "01a2ad8c-e206-71a3-8417-90727b49b2f6";

/// Creates the history of the fixture thread on its start date.
pub(super) fn write_history(home: &Path) {
    let day = home.join("sessions/2026/12/25");
    fs::create_dir_all(&day).unwrap();
    fs::write(day.join(format!("rollout-time-{THREAD}.jsonl")), "").unwrap();
}

/// The client end and the server end of a connection. The server end already sent `bytes`. With
/// `bytes` it sends no more, so the client sees the end after them.
pub(super) fn connection(bytes: &[u8]) -> (UnixStream, UnixStream) {
    let (client, mut server) = UnixStream::pair().unwrap();
    client.set_nonblocking(true).unwrap();
    if !bytes.is_empty() {
        server.write_all(bytes).unwrap();
        server.shutdown(Shutdown::Write).unwrap();
    }
    (client, server)
}

/// A client whose server sends `messages` and then closes the connection.
pub(super) fn client(messages: &[Value]) -> (Result<Client, ClientError>, UnixStream) {
    let mut bytes = ACCEPTED.to_vec();
    for message in messages {
        bytes.extend(frame(TEXT_FRAME, message.to_string().as_bytes()));
    }
    let (client, server) = connection(&bytes);
    (Client::connect(client, &mut tests::ample()), server)
}

/// The reply of a server that starts the protocol.
pub(super) fn started() -> Value { json!({ "id": 1, "result": {} }) }

/// One frame of the server. `payload` has fewer than 65,536 bytes.
pub(super) fn frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = vec![kind];
    match u8::try_from(payload.len()) {
        Ok(length) if length < SHORT_LENGTH => frame.push(length),
        _ => {
            frame.push(SHORT_LENGTH);
            frame.extend(u16::try_from(payload.len()).unwrap().to_be_bytes());
        },
    }
    frame.extend(payload);
    frame
}

pub(super) fn skip_request(server: &mut UnixStream) {
    let mut request = vec![0; UPGRADE_REQUEST.len()];
    server.read_exact(&mut request).unwrap();
}

/// Reads one frame of the client, and gives its kind and its payload without the mask.
pub(super) fn read_frame(server: &mut UnixStream) -> (u8, Vec<u8>) {
    let [kind, length] = read_array(server);
    assert_ne!(length & MASKED, 0);
    let length = match length & !MASKED {
        SHORT_LENGTH => u16::from_be_bytes(read_array(server)).into(),
        WIDE_LENGTH => u64::from_be_bytes(read_array(server)),
        length => length.into(),
    };
    assert_eq!(read_array(server), MASK);
    let mut payload = vec![0; usize::try_from(length).unwrap()];
    server.read_exact(&mut payload).unwrap();
    for (byte, mask) in payload.iter_mut().zip(MASK.iter().cycle()) {
        *byte ^= mask;
    }
    (kind, payload)
}

fn read_array<const LENGTH: usize>(server: &mut UnixStream) -> [u8; LENGTH] {
    let mut bytes = [0; LENGTH];
    server.read_exact(&mut bytes).unwrap();
    bytes
}
