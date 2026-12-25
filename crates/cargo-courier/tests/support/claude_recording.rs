//! What only the tests of `send` require from the recipient of the Claude route.

use std::fs;
use std::io;
use std::path::PathBuf;

use serde_json::json;

use super::claude_peers;
use super::claude_peers::ClaudePeers;
use super::claude_peers::RECIPIENT_RECORD;
use super::claude_peers::SESSIONS;
use super::claude_peers::SMALL_RECORD;

/// The size of each record of `ClaudePeers::add_large_records`, the largest that the program reads.
const LARGE_RECORD_BYTES: usize = 4_096;
/// These records alone have 131,072 bytes, the limit of one search. The records of the two
/// conversations bring the sum above it.
const LARGE_RECORDS: usize = 32;
/// The number of small records after a queue row. A command with the smallest read limit cannot
/// read all of them.
const LATER_RECORDS: usize = 64 * 1_024;

/// What the transcript of the recipient shows about a message that it takes.
#[derive(Clone, Copy)]
pub(crate) enum Recording {
    /// The conversation read the message.
    Written,
    /// The message waits in the input queue. `LATER_RECORDS` come after its row.
    Queued,
    Missing,
    /// The transcript is empty, so no later check can find the message.
    TranscriptEmptied,
}

impl ClaudePeers<'_> {
    /// Delivers the next request as `deliver_next_with` does. The transcript shows `recording`.
    pub(crate) fn deliver_next(&self, recording: Recording) -> io::Result<String> {
        self.deliver_next_with(|envelope| match recording {
            Recording::Written => self.record(envelope),
            Recording::Queued => self.queue(envelope),
            Recording::Missing => Ok(()),
            Recording::TranscriptEmptied => fs::write(self.scene.transcript(), ""),
        })
    }

    /// Does the work of the Courier for the next request, and ends the conversation of the
    /// recipient before the input of the Courier. The Courier gets no reply.
    pub(crate) fn lose_recipient(&self) -> io::Result<()> {
        let request = self.next_request()?;
        fs::remove_file(self.scene.home.join(SESSIONS).join(RECIPIENT_RECORD))?;
        let mut submitted = claude_peers::submit(&request, &claude_peers::envelope(&request)?)?;
        claude_peers::assert_no_reply(&mut submitted.courier)
    }

    /// Adds valid session records of other conversations. All records together are then above the
    /// limit of one search.
    pub(crate) fn add_large_records(&self) -> io::Result<()> {
        let record = json!({ "pid": 1, "sessionId": "other", "procStart": "1" }).to_string();
        // The spaces do not change the value of the record.
        let record = format!("{record:<LARGE_RECORD_BYTES$}");
        self.large_records()
            .try_for_each(|path| fs::write(path, &record))
    }

    pub(crate) fn remove_large_records(&self) -> io::Result<()> {
        self.large_records().try_for_each(fs::remove_file)
    }

    fn large_records(&self) -> impl Iterator<Item = PathBuf> {
        let sessions = self.scene.home.join(SESSIONS);
        (0..LARGE_RECORDS).map(move |number| sessions.join(format!("other-{number}.json")))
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
