//! What the tests of `send` and the scenarios of `measure` do on the Claude route.

use std::io;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Write;
use std::os::unix::net::UnixStream;

use serde_json::json;

use super::claude_peers;
use super::claude_peers::ClaudePeers;
use super::claude_peers::HEAD_END;
use super::claude_peers::SMALL_RECORD;

/// The number of small records after a queue row. A command with the smallest read limit cannot
/// read all of them, and also not one whose allowance only pays for a delivery.
const LATER_RECORDS: usize = 64 * 1_024;
/// The first line of the call that `hook-check` makes.
const POST_VERIFY: &str = "POST /verify HTTP/1.1";

/// What the transcript of the recipient shows about a message that it takes.
#[derive(Clone, Copy)]
pub(crate) enum Recording {
    /// The conversation read the message.
    Written,
    /// The message waits in the input queue. `LATER_RECORDS` come after its row.
    Queued,
    Missing,
}

impl ClaudePeers<'_> {
    /// Delivers the next request as `deliver_next_with` does. The transcript shows `recording`.
    /// `when_recorded` runs directly after the record of `Recording::Written`, and not for another
    /// `recording`.
    pub(crate) fn deliver_next(
        &self,
        recording: Recording,
        when_recorded: impl FnOnce(),
    ) -> io::Result<String> {
        self.deliver_next_with(|envelope| match recording {
            Recording::Written => {
                self.record(envelope)?;
                when_recorded();
                Ok(())
            },
            Recording::Queued => self.queue(envelope),
            Recording::Missing => Ok(()),
        })
    }

    /// Declares a body of `declared` bytes to the next request and sends `sent` bytes of it. The
    /// program must close the connection with no reply. The same request is then delivered as
    /// `Recording::Written`, and the result is the text that arrived.
    pub(crate) fn refuse_large_message(&self, declared: u64, sent: usize) -> io::Result<String> {
        let socket = self.next_socket()?;
        let mut call = claude_peers::connect(&socket)?;
        let head = format!("{POST_VERIFY}\r\nContent-Length: {declared}{HEAD_END}");
        require_refusal(&mut call, &[head.into_bytes(), vec![b' '; sent]].concat())?;
        self.deliver(&self.request_at(&socket)?, |envelope| self.record(envelope))
    }

    /// Writes `length` spaces as the input of the Courier for the next request. The program must
    /// close the connection with no reply, before or after the last byte.
    pub(crate) fn submit_large_request(&self, length: usize) -> io::Result<()> {
        let request = self.next_request()?;
        let mut courier = claude_peers::connect(claude_peers::delivery_socket(&request)?)?;
        require_refusal(&mut courier, &vec![b' '; length])
    }

    /// Ends `listen`, which must end with no error.
    pub(crate) fn finish(mut self) -> io::Result<()> {
        let status = self.end_listen()?;
        claude_peers::require(status.success(), &format!("`listen` ended: {status}"))
    }

    /// Adds the queue row of the message in `envelope` and then `LATER_RECORDS`.
    fn queue(&self, envelope: &str) -> io::Result<()> {
        let row = json!({
            "type": "queue-operation",
            "operation": "enqueue",
            "timestamp": "2026-01-01T00:00:00.000Z",
            "sessionId": self.scene.recipient,
            "content": envelope,
        });
        self.append(&format!("{row}\n{}", SMALL_RECORD.repeat(LATER_RECORDS)))
    }
}

/// Writes `bytes`, and requires that the program closes the connection with no reply, before or
/// after the last byte.
fn require_refusal(stream: &mut UnixStream, bytes: &[u8]) -> io::Result<()> {
    let written = stream.write_all(bytes);
    let mut reply = Vec::new();
    let read = stream.read_to_end(&mut reply).map(drop);
    for result in [written, read] {
        match result {
            // The program closed the connection before it read each byte.
            // macOS gives `NotConnected` when the close comes during a write.
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::NotConnected
                ) => {},
            result => result?,
        }
    }
    claude_peers::require(reply.is_empty(), &String::from_utf8_lossy(&reply))
}
