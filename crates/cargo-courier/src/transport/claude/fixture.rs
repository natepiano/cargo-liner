//! The values and the other ends of connections that several tests of the route use.

use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::process::Child;
use std::thread;
use std::thread::JoinHandle;

use serde_json::Value;
use serde_json::json;
use tempfile::Builder;
use tempfile::TempDir;

use super::constants::ENVELOPE_CLOSE;
use super::constants::ENVELOPE_OPEN;
use super::frame::Frame;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::transport::Submission;

/// A process that ends with its test.
pub(super) struct OwnedChild(pub(super) Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A thread that has the other end of a connection. The drop closes the connection, so the thread
/// ends also after a failed test.
pub(super) struct Peer {
    stream: UnixStream,
    /// Absent after `join`.
    thread: Option<JoinHandle<Vec<u8>>>,
}

impl Peer {
    pub(super) fn start(
        stream: UnixStream,
        act: impl FnOnce(&UnixStream) -> Vec<u8> + Send + 'static,
    ) -> Self {
        let peer_stream = stream.try_clone().unwrap();
        Self {
            stream,
            thread: Some(thread::spawn(move || {
                let bytes = act(&peer_stream);
                // The value `stream` holds the connection open, so the other end sees the end of
                // the bytes only after this.
                let _ = peer_stream.shutdown(Shutdown::Write);
                bytes
            })),
        }
    }

    /// Waits for the bytes that the thread got.
    pub(super) fn join(mut self) -> Vec<u8> { self.thread.take().unwrap().join().unwrap() }
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A folder whose path leaves room for the path of a socket.
pub(super) fn short_folder() -> TempDir { Builder::new().tempdir_in("/tmp").unwrap() }

pub(super) fn submission(text: &str) -> Submission {
    Submission {
        delivery: DeliveryId::new(),
        text:     text.to_owned(),
        checksum: Checksum::of(text),
    }
}

/// The row of Claude with `body` between the tags of its envelope.
pub(super) fn user_row(body: &str) -> Value {
    json!({
        "type": "user",
        "priority": "next",
        "message": {
            "role": "user",
            "content": format!(
                "{ENVELOPE_OPEN} from=\"a\" from-name=\"b c\">\n{body}{ENVELOPE_CLOSE}"
            ),
        },
    })
}

pub(super) fn frame(body: &str) -> Frame {
    let request = format!("{}\n", user_row(body));
    Frame::parse(request.as_bytes(), request.len()).unwrap()
}
